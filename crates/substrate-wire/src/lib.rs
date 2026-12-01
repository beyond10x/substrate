#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use base64::Engine as _;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use thiserror::Error;

pub const API_VERSION: &str = "v1";
/// The complete development contract the daemon and SDK claim together.
///
/// This is the SHA-256 of the inner immutable `bundle.json`, not the outer OCI manifest digest.
/// Moving either member is an explicit coordinated promotion (Atlas ADR 0019).
pub const ADVERTISED_CONTRACT_BUNDLE: &str = "substrate-wire/0.35.0";
pub const ADVERTISED_CONTRACT_BUNDLE_SHA256: &str =
    "904fa415fb82ad5b65a4df861a43cb910c871688297e12b6914977fd2c207390";
pub const MAX_FILE_BYTES: u64 = 1_048_576;
/// Most characters of `old_text` and `new_text` in a v2 file edit and of `text` in a line-patch
/// edit: the `maxLength` their input schemas publish, which JSON Schema counts in characters, not
/// bytes. The server refuses a longer text `request.schema-invalid` before dispatch
/// ([`FileEditInput::validate_text_bounds`], [`FilePatchInput::validate_text_bounds`]).
pub const MAX_FILE_TEXT_CHARS: usize = 1_048_576;
/// Most characters of `content.data` in a v2 file replacement: the canonical base64 of a file of
/// exactly [`MAX_FILE_BYTES`], which ends `==`. It is the second form of the published
/// `canonical-base64-file`, admitted at this length only and only with that ending. The server
/// refuses anything else over [`MAX_FILE_CONTENT_BASE64_CHARS_BELOW_FILE_LIMIT`]
/// `request.schema-invalid` before dispatch ([`FileReplaceInput::validate_text_bounds`]).
pub const MAX_FILE_CONTENT_BASE64_CHARS: usize = 1_398_104;
/// Most characters of `content.data` for a file smaller than [`MAX_FILE_BYTES`]: the `maxLength`
/// of the first form of the published `canonical-base64-file`.
pub const MAX_FILE_CONTENT_BASE64_CHARS_BELOW_FILE_LIMIT: usize = 1_398_100;
/// Most characters of `diff.text` in the result of a v2 file change: the `maxLength` the result
/// schema publishes. A longer diff is cut to it and marked `truncated`.
pub const MAX_FILE_DIFF_TEXT_CHARS: usize = 2_097_152;
pub const MAX_IO_BYTES: u64 = 1_048_576;
pub const MAX_LIST_ITEMS: u32 = 1_000;
pub const MAX_PATH_DEPTH: usize = 64;
pub const MAX_EVENT_PAGE_ITEMS: u32 = 1_000;
pub const MAX_SNAPSHOT_PAGE_ITEMS: u32 = 1_000;
pub const MAX_CURRENT_WORKSPACES: u64 = 1_024;
pub const MAX_CURRENT_EXECS: u64 = 2_048;
pub const MAX_SNAPSHOT_PROVENANCE_EVENTS: u64 = 1_024;
pub const MAX_EXECUTION_CAPSULE_FILES: u32 = 32;
pub const MAX_EXECUTION_CAPSULE_FILE_BYTES: u64 = 262_144;
pub const MAX_EXECUTION_CAPSULE_BYTES: u64 = 524_288;
pub const MIN_STORAGE_QUOTA_BYTES: u64 = 1_048_576;
pub const MAX_STORAGE_QUOTA_BYTES: u64 = 1_099_511_627_776;
pub const MIN_STORAGE_QUOTA_INODES: u64 = 16;
pub const MAX_STORAGE_QUOTA_INODES: u64 = 1_048_576;
/// The unit a storage quota's `max_bytes` is a multiple of: the schema's `multipleOf` on
/// `storage-limit` (design 27, amendment 3).
pub const STORAGE_QUOTA_BYTES_UNIT: u64 = 1_024;
/// A start asked for `measurements` on a host without the `exec.resource-usage` fact (ADR 0021).
pub const EXEC_METRICS_UNSERVED: &str = "exec.metrics-unserved";
/// A start asked for `scratch` on a host without the `exec.scratch-quota` fact (ADR 0020).
pub const EXEC_SCRATCH_QUOTA_UNSERVED: &str = "exec.scratch-quota-unserved";
/// A start's `scratch` exceeds, or is not aligned to, the host's proved quota (ADR 0020).
pub const EXEC_SCRATCH_QUOTA_LIMIT: &str = "exec.scratch-quota-limit";
/// A start's `workspace_access` broke a rule of [`validate_workspace_access`] (ADR 0023).
pub const EXEC_WORKSPACE_ACCESS_INVALID: &str = "exec.workspace-access-invalid";
/// A start asked for read-only or scoped workspace access on a host that has not proved it
/// (ADR 0023).
pub const EXEC_WORKSPACE_SCOPED_WRITE_UNSERVED: &str = "exec.workspace-scoped-write-unserved";
/// A writable workspace subtree is not present (ADR 0023).
pub const EXEC_WORKSPACE_SUBTREE_ABSENT: &str = "exec.workspace-subtree-absent";
/// A writable workspace subtree is reached through a symlink (ADR 0023).
pub const EXEC_WORKSPACE_SUBTREE_SYMLINK: &str = "exec.workspace-subtree-symlink";
/// A writable workspace subtree is not a directory (ADR 0023).
pub const EXEC_WORKSPACE_SUBTREE_NOT_DIRECTORY: &str = "exec.workspace-subtree-not-directory";
/// A writable workspace subtree changed between admission and pinning (ADR 0023).
pub const EXEC_WORKSPACE_SUBTREE_CHANGED: &str = "exec.workspace-subtree-changed";

/// One refusal an exec field raises, as the bundle publishes it on that member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecFieldRefusal {
    /// The start member that raises it.
    pub member: &'static str,
    pub code: &'static str,
    pub status: u16,
    pub class: &'static str,
}

const fn field_refusal(
    member: &'static str,
    code: &'static str,
    status: u16,
    class: &'static str,
) -> ExecFieldRefusal {
    ExecFieldRefusal {
        member,
        code,
        status,
        class,
    }
}

/// Every refusal `measurements`, `scratch` and `workspace_access` raise, on exec start and session
/// start alike (design 27, amendment 2).
///
/// The one place the set is written down for the bundle: from `0.23.0` on, the bundle check asks
/// each start schema to publish exactly these rows on each member.
pub const EXEC_FIELD_REFUSALS: [ExecFieldRefusal; 9] = [
    field_refusal("measurements", EXEC_METRICS_UNSERVED, 501, "unserved"),
    field_refusal("scratch", EXEC_SCRATCH_QUOTA_UNSERVED, 501, "unserved"),
    field_refusal("scratch", EXEC_SCRATCH_QUOTA_LIMIT, 507, "exhausted"),
    field_refusal(
        "workspace_access",
        EXEC_WORKSPACE_ACCESS_INVALID,
        422,
        "refused",
    ),
    field_refusal(
        "workspace_access",
        EXEC_WORKSPACE_SCOPED_WRITE_UNSERVED,
        501,
        "unserved",
    ),
    field_refusal(
        "workspace_access",
        EXEC_WORKSPACE_SUBTREE_ABSENT,
        422,
        "refused",
    ),
    field_refusal(
        "workspace_access",
        EXEC_WORKSPACE_SUBTREE_SYMLINK,
        422,
        "refused",
    ),
    field_refusal(
        "workspace_access",
        EXEC_WORKSPACE_SUBTREE_NOT_DIRECTORY,
        422,
        "refused",
    ),
    field_refusal(
        "workspace_access",
        EXEC_WORKSPACE_SUBTREE_CHANGED,
        422,
        "refused",
    ),
];
pub const RESOURCE_USAGE_SAMPLE_INTERVAL_MS: u64 = 1_000;
/// The fact that publishes the event stream's caps, lifetime and refusal (ADR 0042).
pub const EVENTS_STREAM_BOUNDS_FACT: &str = "events.stream-bounds";
/// The fact that publishes the metrics stream's caps, lifetime and refusal (ADR 0042).
pub const METRICS_STREAM_BOUNDS_FACT: &str = "metrics.stream-bounds";
/// The fact that publishes the session attachment's caps, lifetime and refusal (ADR 0042).
pub const SESSIONS_ATTACHMENT_BOUNDS_FACT: &str = "sessions.attachment-bounds";
/// Event streams one subject may hold at once (ADR 0042, `events.stream-bounds`).
pub const EVENT_STREAMS_PER_SUBJECT: u32 = 4;
/// Event streams one deployment serves at once (ADR 0042, `events.stream-bounds`).
pub const EVENT_STREAMS_GLOBAL: u32 = 64;
/// The refusal an event stream past either cap earns, `429` (ADR 0042).
pub const EVENT_STREAM_CAPACITY: &str = "event.stream-capacity";
/// Metrics streams one subject may hold at once (ADR 0042, `metrics.stream-bounds`).
pub const METRICS_STREAMS_PER_SUBJECT: u32 = 4;
/// Metrics streams one deployment serves at once (ADR 0042, `metrics.stream-bounds`).
pub const METRICS_STREAMS_GLOBAL: u32 = 64;
/// The refusal a metrics stream past either cap earns, `429` (ADR 0042).
pub const METRICS_STREAM_CAPACITY: &str = "metrics.stream-capacity";
/// Session attachments one subject may hold at once (ADR 0042 decision 4,
/// `sessions.attachment-bounds`).
pub const SESSION_ATTACHMENTS_PER_SUBJECT: u32 = 16;
/// Attachments one session may hold at once (ADR 0042, `sessions.attachment-bounds`).
pub const SESSION_ATTACHMENTS_PER_SESSION: u32 = 1;
/// Session attachments one deployment serves at once (ADR 0042, `sessions.attachment-bounds`).
pub const SESSION_ATTACHMENTS_GLOBAL: u32 = 32;
/// How long an upgraded stream or attachment lives at most, in milliseconds (ADR 0041, ADR 0042).
pub const UPGRADED_STREAM_LIFETIME_MS: u64 = 3_600_000;
pub const EXEC_SCRATCH_MOUNT: &str = "/scratch";
/// Where the workspace appears inside every confined run, and the working directory a start that
/// names none begins in (design 26 § 1).
pub const EXEC_WORKSPACE_MOUNT: &str = "/workspace";
/// Longest working directory a start may name, in UTF-8 bytes (design 26 § 1).
///
/// The kernel's `PATH_MAX`. Bytes, not characters: the kernel counts bytes, and the bundle's
/// `maxLength` counts characters, so the schema states the same number and this crate is the
/// stricter of the two for a non-ASCII path.
pub const MAX_WORKDIR_BYTES: usize = 4_096;
/// The fact a host publishes when its driver applies a requested working directory (design 26).
pub const EXEC_WORKDIR_FACT: &str = "exec.workdir";
/// A working directory that is not absolute and lexically normal, or is too long (design 26).
pub const EXEC_WORKDIR_INVALID: &str = "exec.workdir-invalid";
/// A working directory at or beneath no mount this start places (design 26).
pub const EXEC_WORKDIR_OUTSIDE_MOUNTS: &str = "exec.workdir-outside-mounts";
/// A working directory that is not a directory in the sandbox, or is reached through a symlink
/// (design 26).
pub const EXEC_WORKDIR_MISSING: &str = "exec.workdir-missing";
/// A working directory was named and this host publishes no [`EXEC_WORKDIR_FACT`] (design 26).
pub const EXEC_WORKDIR_UNSERVED: &str = "exec.workdir-unserved";
/// An aperture list naming fewer than two apertures (design 26 § 2).
pub const EXEC_APERTURES_TOO_FEW: &str = "exec.apertures-too-few";
/// An aperture list naming more than [`MAX_EGRESS_APERTURES`] apertures (design 26 § 2).
pub const EXEC_APERTURES_TOO_MANY: &str = "exec.apertures-too-many";
/// An aperture list naming one aperture twice (design 26 § 2).
pub const EXEC_APERTURE_LISTED_TWICE: &str = "exec.aperture-listed-twice";
/// An aperture list naming two apertures whose declared hosts are one host name, so the generated
/// host mapping could reach only one of them by that name (design 26 § 2).
pub const EXEC_APERTURE_HOST_LISTED_TWICE: &str = "exec.aperture-host-listed-twice";
/// A start selected a declared local endpoint whose mechanism this host has not proved
/// (ADR 0054 decision 9).
pub const EXEC_LOCAL_ENDPOINTS_UNSERVED: &str = "exec.local-endpoints-unserved";
/// A start named `sandbox.local_endpoint_key` and selected no local endpoint (ADR 0054
/// decision 9).
pub const EXEC_LOCAL_ENDPOINT_KEY_WITHOUT_ENDPOINT: &str =
    "exec.local-endpoint-key-without-endpoint";
/// A start named a key another live run holds on the same local endpoint (ADR 0054 decision 6).
pub const EXEC_LOCAL_ENDPOINT_KEY_IN_USE: &str = "exec.local-endpoint-key-in-use";
/// The longest `sandbox.local_endpoint_key`, in bytes (ADR 0054 decision 3). The key is the name
/// of a socket in the declared directory, so it is short and holds no `.` and no `/`.
pub const MAX_LOCAL_ENDPOINT_KEY_BYTES: usize = 64;
/// What a local endpoint's `destination` begins with, in the fact and the applied aperture: the
/// declared port follows (ADR 0054 decisions 7 and 8). No host path is ever published.
pub const LOCAL_ENDPOINT_DESTINATION_PREFIX: &str = "local:";
/// An image's digest is not `sha256:` and 64 lower-case hex digits (ADR 0055 decision 8).
pub const IMAGE_DIGEST_INVALID: &str = "image.digest-invalid";
/// The `image.archive` fact is absent, so no image is received and no start names one (ADR 0055
/// decisions 6 and 8).
pub const IMAGE_ARCHIVE_UNSERVED: &str = "image.archive-unserved";
/// A chunk whose `offset` is not the number of bytes the image received, or a chunk of an image
/// that is no longer receiving (ADR 0055 decision 2).
pub const IMAGE_CHUNK_OUT_OF_ORDER: &str = "image.chunk-out-of-order";
/// The bytes received are not the `size_bytes` the create declared: fewer at completion, or a
/// chunk that would pass them (ADR 0055 decision 3).
pub const IMAGE_SIZE_MISMATCH: &str = "image.size-mismatch";
/// The sha256 of the bytes received is not the digest the create named; the refusal states the
/// observed digest, and the record and the staging file are gone (ADR 0055 decision 3).
pub const IMAGE_DIGEST_MISMATCH: &str = "image.digest-mismatch";
/// A malformed tar or gzip stream (ADR 0055 decision 4).
pub const IMAGE_ARCHIVE_INVALID: &str = "image.archive-invalid";
/// An entry the unpack does not create: a refused kind or path, a link beneath a link, a hard link
/// to anything but a regular file of the same archive (ADR 0055 decision 4).
pub const IMAGE_ENTRY_REFUSED: &str = "image.entry-refused";
/// The archive passes a bound of the `image.archive` fact: its bytes, the bytes it inflates to or
/// its entries (ADR 0055 decision 4).
pub const IMAGE_ARCHIVE_LIMIT: &str = "image.archive-limit";
/// The subject already receives [`MAX_RECEIVING_IMAGES_PER_SUBJECT`] images (ADR 0055 decision 6).
pub const IMAGE_LIMIT: &str = "image.limit";
/// A create or complete would pass [`MAX_IMAGE_RECORDS_PER_SUBJECT`] records of the subject,
/// [`MAX_IMAGES`] records of the deployment, or the byte bounds of the store (ADR 0055 decision
/// 6 and its amendment of 2026-11-28). The answer names no other subject.
pub const IMAGE_STORE_FULL: &str = "image.store-full";
/// No image of this digest is a record of the requesting subject (ADR 0055 decision 1).
pub const IMAGE_NOT_FOUND: &str = "image.not-found";
/// A delete of an image a live run holds (ADR 0055 decision 6).
pub const IMAGE_IN_USE: &str = "image.in-use";
/// A mount the start asks for beneath an image entry that the image does not hold (ADR 0055
/// decision 7).
pub const IMAGE_MOUNT_TARGET_ABSENT: &str = "image.mount-target-absent";
/// A start on an image whose `env.set` carries `PWD` (ADR 0055 decision 7).
pub const IMAGE_ENV_PWD_UNSERVED: &str = "image.env-pwd-unserved";
/// A start on an image that carries an executable list (ADR 0055 decision 7).
pub const IMAGE_EXEC_LISTS_UNSERVED: &str = "image.exec-lists-unserved";
/// A start on an image whose tree has more than [`MAX_IMAGE_VIEW_ENTRIES`] top-level entries, each
/// of which the run's view binds by its own descriptor.
pub const IMAGE_VIEW_ENTRIES_EXCEEDED: &str = "image.view-entries-exceeded";
/// A create of `kind: "oci"` on a host that did not prove an OCI image unpacks and a run reads a
/// file of it, so no OCI image is received (ADR 0059 decision 9).
pub const IMAGE_OCI_UNSERVED: &str = "image.oci-unserved";
/// The manifest of an OCI image is an image index or a manifest list: the caller selects the
/// platform (ADR 0059 decision 2).
pub const IMAGE_INDEX_UNSERVED: &str = "image.index-unserved";
/// A layer of an OCI image whose media type is neither `tar` nor `tar+gzip` (ADR 0059 decision
/// 4).
pub const IMAGE_LAYER_MEDIA_TYPE_UNSERVED: &str = "image.layer-media-type-unserved";
/// A manifest naming more than [`MAX_IMAGE_LAYERS`] layers, or a chunk that opens a blob past its
/// record's count: one for an archive, [`MAX_IMAGE_BLOBS`] for an OCI image (ADR 0059 decision
/// 4).
pub const IMAGE_LAYERS_EXCEEDED: &str = "image.layers-exceeded";
/// The capability fact of ADR 0055 decision 8.
pub const IMAGE_ARCHIVE_FACT: &str = "image.archive";
/// The capability fact of ADR 0059 decision 9: a throwaway OCI image was unpacked and a run read
/// a file of it.
pub const IMAGE_OCI_FACT: &str = "image.oci";
/// The most layers one OCI image has (ADR 0059 decision 4).
pub const MAX_IMAGE_LAYERS: u64 = 128;
/// The most blobs one OCI upload stages: the manifest, the config and [`MAX_IMAGE_LAYERS`]
/// layers.
pub const MAX_IMAGE_BLOBS: u64 = MAX_IMAGE_LAYERS + 2;
/// What every image digest begins with; 64 lower-case hex digits follow.
pub const IMAGE_DIGEST_PREFIX: &str = "sha256:";
/// The most archive bytes one `images.chunk` carries, before base64: the figure of
/// [`MAX_FILE_BYTES`] (ADR 0055 decision 2).
pub const MAX_IMAGE_CHUNK_BYTES: u64 = 1_048_576;
/// The most archive bytes one image may have: design 01 § 10's ceiling (ADR 0055 decision 4). A
/// deployment may lower it; the fact states the effective value.
pub const MAX_IMAGE_ARCHIVE_BYTES: u64 = 104_857_600;
/// The most bytes one archive may inflate to, counted while inflating (ADR 0055 decision 4).
pub const MAX_IMAGE_UNPACKED_BYTES: u64 = 1_073_741_824;
/// The most entries one archive may create (ADR 0055 decision 4).
pub const MAX_IMAGE_ENTRIES: u64 = 65_536;
/// The longest path of an archive entry, in bytes (ADR 0055 decision 4).
pub const MAX_IMAGE_PATH_BYTES: u64 = 4_095;
/// The longest target text of a symbolic link in an archive, in bytes (ADR 0055 decision 4).
pub const MAX_IMAGE_LINK_TARGET_BYTES: u64 = 4_095;
/// How long an image may stay `receiving` before it is removed with its staging file (ADR 0055
/// decision 6).
pub const IMAGE_RECEIVE_TTL_MS: u64 = 900_000;
/// The most images one subject may be receiving at once (ADR 0055 decision 6).
pub const MAX_RECEIVING_IMAGES_PER_SUBJECT: u64 = 4;
/// The most image records of a deployment, and so the most trees an available record names
/// (ADR 0055 decision 6, amended 2026-11-28).
pub const MAX_IMAGES: u64 = 64;
/// The most image records one subject holds, `receiving` and `available` together (ADR 0055,
/// amendment of 2026-11-28).
pub const MAX_IMAGE_RECORDS_PER_SUBJECT: u64 = 16;
/// The most top-level entries the view of a run on an image binds.
pub const MAX_IMAGE_VIEW_ENTRIES: u64 = 256;
/// How many host directories one start may declare read-only (ADR 0010, amended 2026-11-20).
///
/// Small on purpose. A closure that needs many roots is a closure that should be assembled rather
/// than enumerated, and a long list is a request nobody reviewed. Eight from bundle `0.27.0`;
/// bundles `0.23.0` to `0.26.0` publish four.
pub const MAX_READ_ONLY_ROOTS: u32 = 8;
/// The fact a host publishes with the served bound on declared read-only roots (ADR 0010, bundle
/// `0.23.0`).
pub const EXEC_READ_ONLY_ROOTS_FACT: &str = "exec.read-only-roots";
/// A declared root broke a lexical rule of [`validate_read_only_roots`]: the bound, the path form,
/// a reserved, duplicate or overlapping mount (ADR 0010, ADR 0015).
pub const READ_ONLY_ROOT_INVALID: &str = "exec.read-only-root-invalid";
/// A declared root's host path is not present, or not reachable, on this host (ADR 0010).
pub const READ_ONLY_ROOT_ABSENT: &str = "exec.read-only-root-absent";
/// A declared root's host path is not a directory, or is reached through a symlink (ADR 0010,
/// design 26 § 3).
pub const READ_ONLY_ROOT_NOT_A_DIRECTORY: &str = "exec.read-only-root-not-a-directory";
/// Every refusal a declared read-only root can raise, all `422 refused` before dispatch (ADR 0010).
///
/// The one place the set is written down for the bundle: the `0.23.0` additions check asks the
/// bundle to publish exactly this set.
pub const READ_ONLY_ROOT_REFUSAL_CODES: [&str; 3] = [
    READ_ONLY_ROOT_INVALID,
    READ_ONLY_ROOT_ABSENT,
    READ_ONLY_ROOT_NOT_A_DIRECTORY,
];
/// The message of [`READ_ONLY_ROOT_ABSENT`] for a host path with nothing at it.
pub const READ_ONLY_ROOT_ABSENT_MESSAGE: &str =
    "A declared read-only root is not present on this host.";
/// The message of [`READ_ONLY_ROOT_NOT_A_DIRECTORY`].
pub const READ_ONLY_ROOT_NOT_A_DIRECTORY_MESSAGE: &str =
    "A declared read-only root is not a directory, or is reached through a symlink.";

/// The message of [`READ_ONLY_ROOT_INVALID`] for the rule `error` names: one source for the
/// daemon's answer and the bundle's published one.
#[must_use]
pub fn read_only_root_invalid_message(error: &WireValidationError) -> String {
    format!("A declared read-only root is invalid: {error}")
}
/// How many single host files one start may declare read-only (ADR 0033).
///
/// Enough for the handful of programs and configuration files one gate run names, and too few to
/// rebuild a directory file by file: a closure that needs more is a root or a capsule. It also
/// bounds what one start adds to the confinement command — this many pinned descriptors and three
/// bubblewrap arguments each.
pub const MAX_READ_ONLY_FILES: u32 = 16;
/// Longest declared read-only file `host_path` or `mount`, in UTF-8 bytes (ADR 0033).
///
/// Below the kernel's 4096-byte `PATH_MAX`, terminator included, with room for the prefix the
/// confinement backend puts in front of a mount while it builds the sandbox root (bubblewrap
/// prepends `/newroot`; measured, a 4087-byte mount binds and a 4088-byte one fails). So no path
/// this crate admits reaches the kernel's name-length refusal. Bytes, not characters: the kernel
/// counts bytes, and the bundle's `maxLength` counts characters, so the schema states the same
/// number and this crate is the stricter of the two for a non-ASCII path.
pub const MAX_READ_ONLY_FILE_PATH_BYTES: usize = 4_000;
/// Longest component of a declared read-only file path, in UTF-8 bytes: the kernel's `NAME_MAX`
/// (ADR 0033).
pub const MAX_READ_ONLY_FILE_COMPONENT_BYTES: usize = 255;
/// `read_only_files` holds more entries than [`MAX_READ_ONLY_FILES`] (ADR 0033).
pub const READ_ONLY_FILES_EXCEEDED: &str = "exec.read-only-files-exceeded";
/// A declared file's host path or mount is not absolute and canonical (ADR 0033).
pub const READ_ONLY_FILE_PATH_INVALID: &str = "exec.read-only-file-path-invalid";
/// A declared file's mount equals, lies beneath or contains a mount substrate owns (ADR 0033).
pub const READ_ONLY_FILE_MOUNT_RESERVED: &str = "exec.read-only-file-mount-reserved";
/// A declared file's mount collides with a declared root, or nests with another file (ADR 0033).
pub const READ_ONLY_FILE_MOUNT_OVERLAP: &str = "exec.read-only-file-mount-overlap";
/// Two declared files name the same mount (ADR 0033).
pub const READ_ONLY_FILE_MOUNT_DUPLICATE: &str = "exec.read-only-file-mount-duplicate";
/// Files were declared and the capability snapshot publishes no `exec.read-only-files` (ADR 0033).
pub const READ_ONLY_FILES_UNSERVED: &str = "exec.read-only-files-unserved";
/// A declared file's host path is not present on this host (ADR 0033).
pub const READ_ONLY_FILE_ABSENT: &str = "exec.read-only-file-absent";
/// A declared file's host path is reached through a symlink, in any component (ADR 0033).
pub const READ_ONLY_FILE_SYMLINK: &str = "exec.read-only-file-symlink";
/// A declared file's host path is not a regular file (ADR 0033).
pub const READ_ONLY_FILE_NOT_A_FILE: &str = "exec.read-only-file-not-a-file";
/// A declared file passed every rule and its descriptor could not be pinned (ADR 0033).
///
/// Machinery failure, not a refusal: the caller's request was admissible.
pub const READ_ONLY_FILE_PIN_FAILED: &str = "exec.read-only-file-pin-failed";
/// Every refusal a declared read-only file can raise, all before dispatch (ADR 0033).
///
/// The one place the set is written down: the daemon and the host bind their codes from the
/// constants above, and the `0.18.0` additions check asks the bundle to publish exactly this set.
pub const READ_ONLY_FILE_REFUSAL_CODES: [&str; 9] = [
    READ_ONLY_FILES_EXCEEDED,
    READ_ONLY_FILE_PATH_INVALID,
    READ_ONLY_FILE_MOUNT_RESERVED,
    READ_ONLY_FILE_MOUNT_OVERLAP,
    READ_ONLY_FILE_MOUNT_DUPLICATE,
    READ_ONLY_FILES_UNSERVED,
    READ_ONLY_FILE_ABSENT,
    READ_ONLY_FILE_SYMLINK,
    READ_ONLY_FILE_NOT_A_FILE,
];
/// How many writable roots one start may declare (ADR 0038).
pub const MAX_WRITABLE_ROOTS: u32 = 8;
/// Longest writable root mount, in UTF-8 bytes (ADR 0038): the bound a read-only file path has,
/// for the same reason ([`MAX_READ_ONLY_FILE_PATH_BYTES`]).
pub const MAX_WRITABLE_ROOT_MOUNT_BYTES: usize = MAX_READ_ONLY_FILE_PATH_BYTES;
/// The fact listing the operator-declared writable host root names this host serves (ADR 0038).
pub const EXEC_WRITABLE_ROOTS_HOST_FACT: &str = "exec.writable-roots.host";
/// The fact a host publishes when it binds a Git checkout workspace writable (ADR 0038).
pub const EXEC_WRITABLE_ROOTS_GIT_FACT: &str = "exec.writable-roots.git";
/// `writable_roots` holds more entries than [`MAX_WRITABLE_ROOTS`] (ADR 0038).
pub const EXEC_WRITABLE_ROOTS_EXCEEDED: &str = "exec.writable-roots-exceeded";
/// A host root is not named by a root name, or a Git root not by a workspace id (ADR 0038).
pub const EXEC_WRITABLE_ROOT_NAME_INVALID: &str = "exec.writable-root-name-invalid";
/// A writable root mount is not absolute and canonical within its bounds (ADR 0038).
pub const EXEC_WRITABLE_ROOT_MOUNT_INVALID: &str = "exec.writable-root-mount-invalid";
/// A writable root mount is `/`, or is, lies beneath or contains a reserved mount (ADR 0038).
pub const EXEC_WRITABLE_ROOT_MOUNT_RESERVED: &str = "exec.writable-root-mount-reserved";
/// Two writable roots name the same mount (ADR 0038).
pub const EXEC_WRITABLE_ROOT_MOUNT_DUPLICATE: &str = "exec.writable-root-mount-duplicate";
/// A writable root mount nests with another writable root, or equals or nests with a read-only
/// root or file mount (ADR 0038).
pub const EXEC_WRITABLE_ROOT_MOUNT_OVERLAP: &str = "exec.writable-root-mount-overlap";
/// A host root was named and [`EXEC_WRITABLE_ROOTS_HOST_FACT`] is absent or does not list the
/// name (ADR 0038).
pub const EXEC_WRITABLE_ROOTS_HOST_UNSERVED: &str = "exec.writable-roots-host-unserved";
/// A Git root was named and [`EXEC_WRITABLE_ROOTS_GIT_FACT`] is not published (ADR 0038).
pub const EXEC_WRITABLE_ROOTS_GIT_UNSERVED: &str = "exec.writable-roots-git-unserved";
/// A declared writable host root, or a Git root's checkout, is not present on this host
/// (ADR 0038).
pub const EXEC_WRITABLE_ROOT_ABSENT: &str = "exec.writable-root-absent";
/// A writable root's host path is not a directory, or is reached through a symlink (ADR 0038).
pub const EXEC_WRITABLE_ROOT_NOT_A_DIRECTORY: &str = "exec.writable-root-not-a-directory";
/// A writable root's host path is not owned by the daemon's effective uid (ADR 0038).
pub const EXEC_WRITABLE_ROOT_NOT_OWNED: &str = "exec.writable-root-not-owned";
/// A writable Git root names a workspace not created from a Git source (ADR 0038 kind 2).
pub const EXEC_WRITABLE_ROOT_NOT_GIT: &str = "exec.writable-root-not-git";
/// A writable Git root names the start's own workspace, already mounted at `/workspace`.
pub const EXEC_WRITABLE_ROOT_OWN_WORKSPACE: &str = "exec.writable-root-own-workspace";
/// A writable Git root names a workspace another entry of the same start already names.
pub const EXEC_WRITABLE_ROOT_WORKSPACE_DUPLICATE: &str = "exec.writable-root-workspace-duplicate";
/// The six writable-root refusals a host raises at admission, after every lexical rule and
/// capability check of [`WRITABLE_ROOT_REFUSALS`]: each a 422 `refused` whose message names the
/// root or workspace (ADR 0038).
///
/// The one place the set is written down for the contract: the host binds its codes from these
/// constants, and the `0.22.0` additions check asks the bundle to publish them beside the table.
pub const WRITABLE_ROOT_HOST_REFUSAL_CODES: [&str; 6] = [
    EXEC_WRITABLE_ROOT_ABSENT,
    EXEC_WRITABLE_ROOT_NOT_A_DIRECTORY,
    EXEC_WRITABLE_ROOT_NOT_OWNED,
    EXEC_WRITABLE_ROOT_NOT_GIT,
    EXEC_WRITABLE_ROOT_OWN_WORKSPACE,
    EXEC_WRITABLE_ROOT_WORKSPACE_DUPLICATE,
];
/// The paths a writable root mount may not be, lie beneath or contain (ADR 0038 decision 4); `/`
/// by equality only. The mounts substrate owns ([`RESERVED_MOUNTS`] and the aperture files under
/// `/etc`) are all here or beneath one of these.
pub const WRITABLE_ROOT_RESERVED_MOUNTS: [&str; 12] = [
    "/",
    "/usr",
    "/bin",
    "/lib",
    "/lib64",
    "/proc",
    "/dev",
    "/tmp",
    "/etc",
    EXEC_WORKSPACE_MOUNT,
    EXECUTION_CAPSULE_MOUNT,
    EXEC_SCRATCH_MOUNT,
];
/// Largest number of distinct writable workspace subtrees in one execution.
pub const MAX_WORKSPACE_WRITABLE_SUBTREES: u32 = 64;
/// Longest root name, in bytes: Linux `NAME_MAX` (ADR 0035). Every member is ASCII, so bytes and
/// characters count alike.
pub const MAX_ROOT_NAME_BYTES: usize = 255;
/// How many secret slots one start may name (ADR 0012).
///
/// A slot is a credential, and a process that needs many credentials is a process that has been
/// handed somebody else's authority. Small enough that the `close_range` gap list stays bounded.
pub const MAX_SECRET_SLOTS: u32 = 8;
/// Lowest descriptor a secret slot may be delivered at: above stdio, never on it.
pub const MIN_SECRET_SLOT_FD: u32 = 3;
/// Highest descriptor a secret slot may be delivered at
/// (`docs/design/11-sealed-secret-slots.md` § 10 decision 3).
pub const MAX_SECRET_SLOT_FD: u32 = 63;
/// Largest declared slot file the driver will seal into a `memfd`.
pub const MAX_SECRET_SLOT_BYTES: u64 = 65_536;
/// The one shaped-environment name that carries the slot mapping — names and descriptors only.
///
/// A caller cannot collide with it: every caller-set name containing `secret` is already refused
/// (`crates/substrate-daemon/src/app/operations.rs`, `crates/substrate-host/src/process.rs`).
pub const SECRET_SLOTS_ENV: &str = "SUBSTRATE_SECRET_SLOTS";
/// How many egress apertures one run may select (ADR 0013, amended 2026-11-20).
///
/// An aperture is outbound authority. Design 10 § 9 decision 5 limited the first slice to one
/// aperture per run, and design 26 § 2 lets a run select up to this many by listing them in
/// `apertures`; the n-th listens on `127.0.0.n`. Eight from bundle `0.27.0`, so a box selects two
/// forge hosts, the model host, the control-plane dial-in and its package registries; bundles
/// `0.21.0` to `0.26.0` publish four.
pub const MAX_EGRESS_APERTURES: u32 = 8;
/// How many egress apertures one deployment may declare (ADR 0013, amended 2026-11-18 and
/// 2026-11-20), and so how many the `exec.egress-apertures` fact may list.
///
/// A deployment that needs many apertures is a deployment whose reach nobody reviewed, so the list
/// stays short enough to read; it is above [`MAX_EGRESS_APERTURES`] because one host serves runs
/// that each select a different few. Bundle `0.27.0` publishes it as the fact list's bound;
/// bundles `0.6.0` to `0.26.0` bound that list by the run bound, four.
pub const MAX_DEPLOYMENT_EGRESS_APERTURES: u32 = 12;
/// The address the per-run forwarder listens on inside the run's own network namespace.
///
/// Loopback in a namespace whose only interface is loopback: nothing outside the sandbox can reach
/// it, and the sandbox can reach nothing else (`docs/design/10a-egress-mechanism-spike.md` § 3.1).
pub const APERTURE_LOOPBACK_ADDRESS: &str = "127.0.0.1";
/// Where a generated per-run host mapping is bound, so a declared name resolves to the forwarder.
///
/// The sandbox has no `/etc` but `/etc/alternatives` (ADR 0049;
/// `docs/design/10-destination-bound-egress.md` § 2). This is the whole resolver a run gets:
/// exactly the declared name, exactly loopback, and no `resolv.conf`.
pub const APERTURE_HOSTS_PATH: &str = "/etc/hosts";
/// Where a generated per-run certificate authority bundle is bound.
///
/// TLS is byte-transparent through the forwarder but unverifiable without a trust anchor, which is
/// the open question `docs/design/10a-egress-mechanism-spike.md` § 6 row 4 left. The bytes are
/// snapshotted per run rather than bound from a live host path, so a rotation mid-run cannot change
/// what a running child trusts — the same shape design 10 § 9 decision 2 gives `/etc/hosts`.
pub const APERTURE_CA_BUNDLE_PATH: &str = "/etc/ssl/certs/ca-certificates.crt";
pub const EXECUTION_CAPSULE_MOUNT: &str = "/runtime";
/// Hash-domain separator for the capsule manifest. A wire-visible protocol byte string:
/// `contracts/substrate-wire/0.4.0/hashing.json` const-pins the same value, and
/// `capsule_manifest_hash_domain_matches_the_contract` binds the two.
pub const EXECUTION_CAPSULE_HASH_DOMAIN: &str = "b10x.execution-capsule.v1";
pub const OPERATION_LEDGER_SUBJECT_MAX_ROWS: u64 = 100_000;
pub const OPERATION_LEDGER_SUBJECT_MAX_BYTES: u64 = 512 * 1024 * 1024;
pub const OPERATION_LEDGER_GLOBAL_MAX_ROWS: u64 = 1_000_000;
pub const OPERATION_LEDGER_GLOBAL_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// The bytes of compact JSON the operation ledger reserves for the success result of one
/// operation (ADR 0053 decision 4): 512 KiB less the 71 bytes a terminal success adds around
/// its result. The `widest_json_bytes` of a result type is compared with it.
/// `the_default_reserve_is_the_published_result_bound` in the store's tests holds the store's
/// default reserve to this number.
pub const OPERATION_RESULT_MAX_JSON_BYTES: u64 = 524_217;
/// The refusal of a mutation no success result of which the operation ledger can record (ADR
/// 0053 decision 1): class `exhausted`, HTTP 429, not retriable, address `result`. It is
/// answered before the mutation's side effect.
pub const OPERATION_RESULT_LIMIT: &str = "operation.result-limit";
/// The error a completed operation ends with when its effect happened and its result is wider
/// than the ledger records (ADR 0053 decision 8): class `failed`, HTTP 500, not retriable,
/// address `result`. The resource's own record is stored whole.
pub const OPERATION_RESULT_UNRECORDED: &str = "operation.result-unrecorded";
pub const MIN_LEASE_TTL_MS: u64 = 1_000;
pub const MAX_LEASE_TTL_MS: u64 = 86_400_000;
pub const LEASE_CLOCK_TOLERANCE_MS: u64 = 30_000;
/// The widest terminal a pty session may declare or resize to, in cells (design 13).
///
/// The kernel field is an `unsigned short`, so 65535 is deliverable; a 65535x65535 window is not a
/// display but an amplification knob, because programs allocate per-cell buffers when the size
/// changes and that allocation is spent from the run's own memory bound. 1000 is above any real
/// terminal — a 4K display at a small font is roughly 400 columns by 100 rows.
pub const MAX_PTY_WINDOW_COLUMNS: u16 = 1_000;
/// The tallest terminal a pty session may declare or resize to, in cells (design 13).
pub const MAX_PTY_WINDOW_ROWS: u16 = 1_000;

/// A `pty` start named a window when the mode forbids one, or omitted the one the mode requires.
pub const SESSION_WINDOW_INVALID: &str = "session.window-invalid";
/// This deployment never proved it can give a confined process a controlling terminal.
pub const SESSION_PTY_UNSERVED: &str = "session.pty-unserved";
/// The host's pty count is full. Retriable: it is a resource other tenants fill and free.
pub const SESSION_PTY_EXHAUSTED: &str = "session.pty-exhausted";
/// A pty was allocated and the driver could not make it usable.
pub const SESSION_PTY_FAILED: &str = "session.pty-failed";
/// A resize named a window outside 1..=1000 cells on an axis.
pub const SESSION_RESIZE_INVALID: &str = "session.resize-invalid";
/// The exec this operation names is not a pty session at all.
pub const SESSION_NOT_PTY: &str = "session.not-pty";
/// The exec is a pty session whose child has already finished, so nothing can observe a change.
pub const SESSION_PTY_ENDED: &str = "session.pty-ended";
/// The kernel refused the resize.
pub const SESSION_RESIZE_FAILED: &str = "session.resize-failed";
/// A pty has no half-close; a client ends input with the terminal's own end-of-file character.
pub const SESSION_INPUT_CLOSE_UNSERVED: &str = "session.input-close-unserved";
/// The declared output bound ended the session (ADR 0014's refusal field, design 13).
pub const SESSION_OUTPUT_LIMIT: &str = "session.output-limit";
/// The live output queue was not drained within its declared bound.
pub const SESSION_OUTPUT_BACKPRESSURE: &str = "session.output-backpressure";

/// The bundle whose result schema the session capability document conforms to.
///
/// **Not the same claim as the `x-b10x-contract` header.** The header is what the *server*
/// advertises, and `AGENTS.md` invariant 6 scopes moving it as its own change with its own clients
/// to notify. This is a field inside one result document, and every released bundle declares it
/// `{"const": "substrate-wire/<that bundle's own version>"}` — `0.3.0` through `0.10.0`, without
/// exception — so its value is definitionally *the bundle whose schema this document conforms to*.
/// Capture selection and published attachment ceilings require the 0.17.0 result schema.
/// `0.18.0` changes no session shape (ADR 0032), so the document still names `0.17.0`.
pub const PIPE_SESSION_CAPABILITY_CONTRACT: &str = "substrate-wire/0.17.0";

/// Hosted production admission received no Identity access credential (ADR 0026).
pub const AUTH_CREDENTIAL_ABSENT: &str = "auth.credential-absent";
/// Identity did not resolve the credential to an authority Substrate can admit (ADR 0026).
pub const AUTH_AUTHORITY_INVALID: &str = "auth.authority-invalid";
/// The resolved authority does not carry the exact scope for the addressed route (ADR 0026).
pub const AUTH_SCOPE_DENIED: &str = "auth.scope-denied";
/// The current Identity authority could not be resolved and no cached authority was used.
pub const AUTH_AUTHORITY_UNAVAILABLE: &str = "auth.authority-unavailable";
/// Every pre-handler refusal the hosted production listener can return.
pub const HOSTED_AUTH_REFUSAL_CODES: [&str; 4] = [
    AUTH_AUTHORITY_INVALID,
    AUTH_AUTHORITY_UNAVAILABLE,
    AUTH_CREDENTIAL_ABSENT,
    AUTH_SCOPE_DENIED,
];

/// TLS 1.3 exporter label for proof-bound network session attachment (ADR 0027).
pub const SESSION_AUTHORITY_EXPORTER_LABEL: &[u8] = b"EXPORTER-Substrate-Session-Authority-v1";
/// Domain separator for the signed network session attachment transcript.
pub const SESSION_AUTHORITY_TRANSCRIPT_DOMAIN: &str = "substrate.session-authority.v1";
/// Maximum lifetime of a minted network session authority.
pub const SESSION_AUTHORITY_LIFETIME_SECONDS: i64 = 60;
/// Maximum accepted difference between a proof timestamp and daemon time.
pub const SESSION_AUTHORITY_PROOF_SKEW_SECONDS: i64 = 10;
/// Maximum number of unexpired authorities retained for one session.
pub const MAX_LIVE_SESSION_AUTHORITIES: u32 = 4;
/// Header carrying the non-secret authority identifier.
pub const SESSION_AUTHORITY_ID_HEADER: &str = "x-substrate-session-authority-id";
/// Header carrying the one-time authority bearer, distinct from hosted Identity authorization.
pub const SESSION_AUTHORITY_BEARER_HEADER: &str = "x-substrate-session-authority";
/// Header carrying the Unix-millisecond instant covered by the channel proof.
pub const SESSION_AUTHORITY_TIMESTAMP_HEADER: &str = "x-substrate-session-timestamp";
/// Header carrying the base64url Ed25519 signature over the channel transcript.
pub const SESSION_AUTHORITY_PROOF_HEADER: &str = "x-substrate-session-proof";
/// A hosted network attachment omitted required authority material.
pub const SESSION_AUTHORITY_ABSENT: &str = "session.authority-absent";
/// A hosted network attachment presented an expired authority.
pub const SESSION_AUTHORITY_EXPIRED: &str = "session.authority-expired";
/// A hosted network attachment presented an authority already consumed.
pub const SESSION_AUTHORITY_REDEEMED: &str = "session.authority-redeemed";
/// Authority material or its key-and-channel proof was invalid.
pub const SESSION_AUTHORITY_UNBOUND: &str = "session.authority-unbound";
/// Every refusal introduced by proof-bound network session authority.
pub const SESSION_AUTHORITY_REFUSAL_CODES: [&str; 4] = [
    SESSION_AUTHORITY_ABSENT,
    SESSION_AUTHORITY_EXPIRED,
    SESSION_AUTHORITY_REDEEMED,
    SESSION_AUTHORITY_UNBOUND,
];

/// The session is not attachable in its current state.
pub const SESSION_NOT_ATTACHABLE: &str = "session.not-attachable";
/// The session already has its single permitted attachment.
pub const SESSION_ALREADY_ATTACHED: &str = "session.already-attached";
/// The bounded attachment capacity is exhausted.
pub const SESSION_ATTACHMENT_CAPACITY: &str = "session.attachment-capacity";
/// The confinement floor sessions require is not available on this host.
pub const SESSION_CONFINEMENT_UNAVAILABLE: &str = "session.confinement-unavailable";
/// The declared session bounds exceed the host profile.
pub const SESSION_LIMIT_UNSERVED: &str = "session.limit-unserved";
/// A raw-pipe process did not expose stdin.
pub const SESSION_STDIN_MISSING: &str = "session.stdin-missing";
/// The selected driver does not serve sessions at all.
pub const SESSION_UNSERVED: &str = "session.unserved";
/// A session cannot use synchronous exec wait.
pub const SESSION_WAIT_INVALID: &str = "session.wait-invalid";

/// How many control frames one attachment may send inside [`SESSION_CONTROL_WINDOW_MS`].
///
/// Published on the session capability document like every other bound a client has to obey. It was
/// the one bound a terminal client is most likely to cross and the only one it could not read.
pub const MAX_SESSION_CONTROLS_PER_WINDOW: u32 = 120;
/// The window [`MAX_SESSION_CONTROLS_PER_WINDOW`] is counted over, in milliseconds.
pub const SESSION_CONTROL_WINDOW_MS: u64 = 60_000;
/// The attachment sent more control frames than the published rate admits.
pub const SESSION_CONTROL_RATE_EXCEEDED: &str = "session.control-rate-exceeded";
/// A session attachment refused a client frame, and the loop could not name the reason more
/// precisely than "the driver refused it". The driver's own code is carried in the message.
pub const SESSION_DRIVER_REFUSED: &str = "session.driver-refused";
/// A client frame is outside the closed vocabulary of the mode this attachment serves.
pub const SESSION_FRAME_INVALID: &str = "session.frame-invalid";
/// Client sequences must be contiguous and start at one.
pub const SESSION_SEQUENCE_INVALID: &str = "session.sequence-invalid";
/// Input content is not valid standard base64.
pub const SESSION_BASE64_INVALID: &str = "session.base64-invalid";
/// A signal frame is outside the closed signal or grace bounds.
pub const SESSION_SIGNAL_INVALID: &str = "session.signal-invalid";
/// Input is already closed and cannot be written or closed again.
pub const SESSION_INPUT_CLOSED: &str = "session.input-closed";
/// The exec this operation names is not a raw-pipe session.
pub const SESSION_NOT_PIPE: &str = "session.not-pipe";
/// One input frame is outside the admitted frame bound.
pub const SESSION_FRAME_LIMIT: &str = "session.frame-limit";
/// Cumulative input is outside the admitted byte bound.
pub const SESSION_INPUT_LIMIT: &str = "session.input-limit";
/// Substrate could not deliver input and does not pretend it arrived.
pub const SESSION_WRITE_FAILED: &str = "session.write-failed";
/// An output read deadline elapsed with no frame.
pub const SESSION_READ_TIMEOUT: &str = "session.read-timeout";
/// A read deadline of zero is not a deadline.
pub const SESSION_TIMEOUT_INVALID: &str = "session.timeout-invalid";

/// Every code a session attachment's `protocol-error` frame may carry.
///
/// This is closed **by construction**, not by convention: [`send a protocol
/// error`](SessionProtocolErrorCode) takes this type and nothing else, so a code outside the set
/// cannot be put on the wire, and [`SessionProtocolErrorCode::classify`] is the only door a driver
/// error comes through. Before it existed the loop forwarded `DriverError::code` verbatim, which
/// could put `exec.cgroup-missing`, `exec.observe-timeout`, `exec.sandbox-unavailable` or
/// `resource.not-found` into a frame whose published `code` is `^session\.[a-z0-9-]+$` — a frame
/// the bundle says cannot exist. Every member below matches that pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionProtocolErrorCode {
    Base64Invalid,
    ControlRateExceeded,
    DriverRefused,
    // `ReadTimeout` and `OutputLimit` are deliberately **not** members. The attachment loop matches
    // `SESSION_READ_TIMEOUT` and continues before anything is classified, so no driver can put it
    // in a frame; and `SESSION_OUTPUT_LIMIT` is only ever an `ExecRefusal` on the durable exec,
    // which a client fetches rather than receives. Publishing either would be the mirror of the
    // dead published code this type was introduced to prevent.
    FrameInvalid,
    FrameLimit,
    InputCloseUnserved,
    InputClosed,
    InputLimit,
    NotPipe,
    NotPty,
    OutputBackpressure,
    PtyEnded,
    PtyUnserved,
    ResizeFailed,
    ResizeInvalid,
    SequenceInvalid,
    SignalInvalid,
    TimeoutInvalid,
    WriteFailed,
}

impl SessionProtocolErrorCode {
    /// Every member, so a caller can enumerate the class rather than remember it.
    pub const ALL: [Self; 19] = [
        Self::Base64Invalid,
        Self::ControlRateExceeded,
        Self::DriverRefused,
        Self::FrameInvalid,
        Self::FrameLimit,
        Self::InputCloseUnserved,
        Self::InputClosed,
        Self::InputLimit,
        Self::NotPipe,
        Self::NotPty,
        Self::OutputBackpressure,
        Self::PtyEnded,
        Self::PtyUnserved,
        Self::ResizeFailed,
        Self::ResizeInvalid,
        Self::SequenceInvalid,
        Self::SignalInvalid,
        Self::TimeoutInvalid,
        Self::WriteFailed,
    ];

    /// The wire word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Base64Invalid => SESSION_BASE64_INVALID,
            Self::ControlRateExceeded => SESSION_CONTROL_RATE_EXCEEDED,
            Self::DriverRefused => SESSION_DRIVER_REFUSED,
            Self::FrameInvalid => SESSION_FRAME_INVALID,
            Self::FrameLimit => SESSION_FRAME_LIMIT,
            Self::InputCloseUnserved => SESSION_INPUT_CLOSE_UNSERVED,
            Self::InputClosed => SESSION_INPUT_CLOSED,
            Self::InputLimit => SESSION_INPUT_LIMIT,
            Self::NotPipe => SESSION_NOT_PIPE,
            Self::NotPty => SESSION_NOT_PTY,
            Self::OutputBackpressure => SESSION_OUTPUT_BACKPRESSURE,
            Self::PtyEnded => SESSION_PTY_ENDED,
            Self::PtyUnserved => SESSION_PTY_UNSERVED,
            Self::ResizeFailed => SESSION_RESIZE_FAILED,
            Self::ResizeInvalid => SESSION_RESIZE_INVALID,
            Self::SequenceInvalid => SESSION_SEQUENCE_INVALID,
            Self::SignalInvalid => SESSION_SIGNAL_INVALID,
            Self::TimeoutInvalid => SESSION_TIMEOUT_INVALID,
            Self::WriteFailed => SESSION_WRITE_FAILED,
        }
    }

    /// The member a driver error belongs to, or [`Self::DriverRefused`] when it belongs to none.
    ///
    /// A driver may return any code at all — `exec.*` and `resource.*` among them — and an
    /// attachment may not put those on the wire. Codes that *are* members keep their name, because
    /// `session.input-limit` tells a client something `session.driver-refused` does not; everything
    /// else is classified, and the driver's own code goes in the frame's human-readable message.
    #[must_use]
    pub fn classify(code: &str) -> Self {
        let mut index = 0;
        while index < Self::ALL.len() {
            let member = Self::ALL[index];
            if member.as_str() == code {
                return member;
            }
            index += 1;
        }
        Self::DriverRefused
    }
}

impl Serialize for SessionProtocolErrorCode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SessionProtocolErrorCode {
    /// Exact match only.
    ///
    /// Deliberately **not** [`Self::classify`]: that maps an unknown word onto `DriverRefused`,
    /// which is right for a driver error the loop is naming and wrong for bytes off the wire — it
    /// would let a peer put any word at all into a frame and have it read back as a member.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let word = String::deserialize(deserializer)?;
        Self::ALL
            .into_iter()
            .find(|member| member.as_str() == word)
            .ok_or_else(|| {
                serde::de::Error::custom(format!(
                    "{word} is outside the closed session protocol-error vocabulary"
                ))
            })
    }
}

/// Every code a session attachment's `protocol-error` frame may carry, as wire words.
///
/// Derived from [`SessionProtocolErrorCode::ALL`] and checked against it by
/// `every_protocol_error_variant_has_a_wire_word`, so a variant added without a word — or a word
/// added without a variant — fails the suite rather than shipping.
pub const SESSION_PROTOCOL_ERROR_CODES: [&str; 19] = [
    SESSION_BASE64_INVALID,
    SESSION_CONTROL_RATE_EXCEEDED,
    SESSION_DRIVER_REFUSED,
    SESSION_FRAME_INVALID,
    SESSION_FRAME_LIMIT,
    SESSION_INPUT_CLOSE_UNSERVED,
    SESSION_INPUT_CLOSED,
    SESSION_INPUT_LIMIT,
    SESSION_NOT_PIPE,
    SESSION_NOT_PTY,
    SESSION_OUTPUT_BACKPRESSURE,
    SESSION_PTY_ENDED,
    SESSION_PTY_UNSERVED,
    SESSION_RESIZE_FAILED,
    SESSION_RESIZE_INVALID,
    SESSION_SEQUENCE_INVALID,
    SESSION_SIGNAL_INVALID,
    SESSION_TIMEOUT_INVALID,
    SESSION_WRITE_FAILED,
];

/// Whether waiting alone can make the same request succeed — the `retriable` a client acts on.
///
/// **Per code, because it is not a property of the class.** `DriverErrorClass::Exhausted` marks
/// every one of its refusals retriable at the port, and that is wrong for most of them:
/// `workspace.write-limit` is `exhausted` and a request over the limit is over the limit however
/// long the client waits. So the daemon flattened *every* driver refusal to `false`, which is what
/// the released bundles pin — `exec.capacity`, `workspace.capacity`,
/// `operation.ledger-capacity`, `snapshot.materialization-limit` and `request.body-limit` all
/// assert `retriable: false` in executable `0.1.0`–`0.4.0` vectors — and that blanket was wrong in
/// the other direction for the one code with a decision behind it.
///
/// Design 13: *"Allocation failure is `exhausted` and retriable because the host's pty count is a
/// global resource other tenants can fill and free."* That is the whole basis of the one `true`
/// below. Every other code keeps the `false` the released bundles pin, because no design decides
/// otherwise and inventing one here is what this table exists to stop.
///
/// `refusals.json`'s `retriable` column is checked against this function, so the published register
/// and the response cannot disagree again.
#[must_use]
pub fn session_refusal_is_retriable(code: &str) -> bool {
    code == SESSION_PTY_EXHAUSTED
}

/// Deployment policy forbids unrecorded capture.
pub const SESSION_CAPTURE_DISALLOWED: &str = "session.capture-disallowed";
/// The selected driver cannot guarantee unrecorded capture.
pub const SESSION_CAPTURE_UNSERVED: &str = "session.capture-unserved";
/// Refusal class introduced with capture selection in 0.17.0.
pub const SESSION_CAPTURE_REFUSAL_CODES: [&str; 2] =
    [SESSION_CAPTURE_DISALLOWED, SESSION_CAPTURE_UNSERVED];

/// **Every** refusal code a session can raise, from either crate, in one place.
///
/// The two arrays below are views of this one — the pty-specific codes and the codes an attachment
/// can put in a frame — and this is the domain the bundle checker ranges over. It exists because a
/// narrower domain let three literals hide: `session.not-attachable`, `session.already-attached`
/// and `session.attachment-capacity` were written out in the daemon rather than bound here, so
/// neither direction of the check saw them and none had a row in the register that says it lists
/// them all. `no_session_refusal_code_is_written_as_a_literal` keeps the class closed by refusing a
/// literal anywhere in either crate's `src/`.
///
/// Ordered by Rust identifier, which is what `rustfmt` and a reader of this file see; that is not
/// the same as wire-word order — `SESSION_INPUT_CLOSED` precedes `SESSION_INPUT_CLOSE_UNSERVED`
/// here and `session.input-close-unserved` precedes `session.input-closed` on the wire. Nothing
/// depends on either order: every consumer collects into a `BTreeSet`.
pub const SESSION_REFUSAL_CODES: [&str; 38] = [
    SESSION_ALREADY_ATTACHED,
    SESSION_ATTACHMENT_CAPACITY,
    SESSION_AUTHORITY_ABSENT,
    SESSION_AUTHORITY_EXPIRED,
    SESSION_AUTHORITY_REDEEMED,
    SESSION_AUTHORITY_UNBOUND,
    SESSION_BASE64_INVALID,
    SESSION_CAPTURE_DISALLOWED,
    SESSION_CAPTURE_UNSERVED,
    SESSION_CONFINEMENT_UNAVAILABLE,
    SESSION_CONTROL_RATE_EXCEEDED,
    SESSION_DRIVER_REFUSED,
    SESSION_FRAME_INVALID,
    SESSION_FRAME_LIMIT,
    SESSION_INPUT_CLOSED,
    SESSION_INPUT_CLOSE_UNSERVED,
    SESSION_INPUT_LIMIT,
    SESSION_LIMIT_UNSERVED,
    SESSION_NOT_ATTACHABLE,
    SESSION_NOT_PIPE,
    SESSION_NOT_PTY,
    SESSION_OUTPUT_BACKPRESSURE,
    SESSION_OUTPUT_LIMIT,
    SESSION_PTY_ENDED,
    SESSION_PTY_EXHAUSTED,
    SESSION_PTY_FAILED,
    SESSION_PTY_UNSERVED,
    SESSION_READ_TIMEOUT,
    SESSION_RESIZE_FAILED,
    SESSION_RESIZE_INVALID,
    SESSION_SEQUENCE_INVALID,
    SESSION_SIGNAL_INVALID,
    SESSION_STDIN_MISSING,
    SESSION_TIMEOUT_INVALID,
    SESSION_UNSERVED,
    SESSION_WAIT_INVALID,
    SESSION_WINDOW_INVALID,
    SESSION_WRITE_FAILED,
];

/// The refusal codes this story introduced, a view of [`SESSION_REFUSAL_CODES`].
///
/// Kept as its own list because `xtask`'s `check_pty_additions` asks a question about `0.10.0`
/// specifically — that the bundle this unit cut names each of them — which is a narrower claim than
/// the register's, and a claim about a version rather than about the crate.
pub const SESSION_PTY_REFUSAL_CODES: [&str; 10] = [
    SESSION_INPUT_CLOSE_UNSERVED,
    SESSION_NOT_PTY,
    SESSION_OUTPUT_LIMIT,
    SESSION_PTY_ENDED,
    SESSION_PTY_EXHAUSTED,
    SESSION_PTY_FAILED,
    SESSION_PTY_UNSERVED,
    SESSION_RESIZE_FAILED,
    SESSION_RESIZE_INVALID,
    SESSION_WINDOW_INVALID,
];

/// The one audience a delegated-context document may name (ADR 0011).
///
/// A wire-visible identifier carrying a former brand name, frozen with the rest of them
/// (`AGENTS.md` § *Safety envelope*). Adopted from identity's published vocabulary
/// (`identity/README.md:144`), not minted here.
pub const DELEGATED_CONTEXT_AUDIENCE: &str = "urn:b10x:substrate";
/// The JOSE `typ` a delegated-context document declares (ADR 0011). Carries no brand token.
pub const DELEGATED_CONTEXT_TYPE: &str = "substrate-delegated-context+jwt";
/// The byte bound a delegated-context document is parsed within, before any decode.
pub const MAX_DELEGATED_CONTEXT_BYTES: usize = 4_096;
/// The longest total lifetime (`exp - iat`) a delegated-context document may declare.
pub const MAX_DELEGATED_CONTEXT_LIFETIME_SECONDS: i64 = 300;
/// The clock skew allowed on either side of the `nbf`/`exp` window.
pub const DELEGATED_CONTEXT_CLOCK_SKEW_SECONDS: i64 = 30;

pub type Labels = BTreeMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mutation<T> {
    pub op: String,
    pub input: T,
    /// The optional signed delegated-context document (ADR 0011).
    ///
    /// A sibling of `op` and `input`, never a member of `input`, so it stays outside the canonical
    /// request hash (design 09 § 4): replaying the same `op` with a *fresh* context is the same
    /// operation and returns the original outcome. Absent, the serialized bytes are exactly what a
    /// `0.6.0` client sent, which is what keeps every frozen bundle's vectors true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_context: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Success<T> {
    pub api_version: String,
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    pub result: T,
}

impl<T> Success<T> {
    pub fn observed(request_id: impl Into<String>, result: T) -> Self {
        Self {
            api_version: API_VERSION.to_owned(),
            request_id: request_id.into(),
            operation: None,
            result,
        }
    }

    pub fn mutation(
        request_id: impl Into<String>,
        operation: impl Into<String>,
        result: T,
    ) -> Self {
        Self {
            api_version: API_VERSION.to_owned(),
            request_id: request_id.into(),
            operation: Some(operation.into()),
            result,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ErrorClass {
    Refused,
    Conflict,
    Unserved,
    Exhausted,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorDetail {
    pub class: ErrorClass,
    pub code: String,
    pub message: String,
    pub retriable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    pub api_version: String,
    pub request_id: String,
    pub error: ErrorDetail,
}

impl Failure {
    pub fn new(request_id: impl Into<String>, error: ErrorDetail) -> Self {
        Self {
            api_version: API_VERSION.to_owned(),
            request_id: request_id.into(),
            error,
        }
    }
}

/// `workspace.adopt` input (ADR 0035): the root name of a directory the operator placed under the
/// workspace root, and labels as `workspace.create` takes them. No lease and no storage limit: the
/// directory belongs to the operator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceAdoptInput {
    #[serde(deserialize_with = "root_name_unchecked")]
    pub root_name: RootName,
    pub labels: Labels,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceCreateInput {
    pub source: WorkspaceSource,
    pub labels: Labels,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<StorageLimit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_ttl_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageLimit {
    pub max_bytes: u64,
    pub max_inodes: u64,
}

impl StorageLimit {
    pub const fn within_contract_bounds(self) -> bool {
        self.max_bytes >= MIN_STORAGE_QUOTA_BYTES
            && self.max_bytes <= MAX_STORAGE_QUOTA_BYTES
            && self.max_inodes >= MIN_STORAGE_QUOTA_INODES
            && self.max_inodes <= MAX_STORAGE_QUOTA_INODES
            && self.max_bytes.is_multiple_of(STORAGE_QUOTA_BYTES_UNIT)
    }
}

/// Decodes a present `scratch`: `null` is refused, not read as absent (design 27, amendment 3).
fn present_storage_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<StorageLimit>, D::Error> {
    StorageLimit::deserialize(deserializer).map(Some)
}

/// Decodes `measurements` as the published list: a repeated measurement is refused, not collapsed
/// (design 27, amendment 3).
fn distinct_measurements<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeSet<ExecMeasurement>, D::Error> {
    let listed = Vec::<ExecMeasurement>::deserialize(deserializer)?;
    let distinct: BTreeSet<ExecMeasurement> = listed.iter().copied().collect();
    if distinct.len() != listed.len() {
        return Err(serde::de::Error::custom(
            "measurements lists one measurement twice",
        ));
    }
    Ok(distinct)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageUsage {
    pub limit: StorageLimit,
    pub used_bytes: u64,
    pub used_inodes: u64,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WorkspaceSource {
    Empty(EmptySource),
    Git(GitSourceEnvelope),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EmptySource {
    #[serde(rename = "empty")]
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitSourceEnvelope {
    pub git: GitSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitSource {
    /// Deployment-configured source binding; never an arbitrary caller-selected credential slot.
    pub source: String,
    /// Non-secret, capability-scoped HTTPS repository locator returned by the source broker.
    pub locator: String,
    /// Provider branch used to obtain the immutable commit. It is metadata, never an assumed name.
    #[serde(rename = "ref")]
    pub reference: String,
    /// Exact provider commit which must become the materialized workspace HEAD.
    pub commit: String,
    pub depth: u16,
}

impl WorkspaceSource {
    pub const fn is_empty(&self) -> bool {
        matches!(self, Self::Empty(EmptySource::Empty))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceState {
    Ready,
    Destroying,
    Destroyed,
    Expired,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LeaseState {
    Active,
    Expiring,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseObservation {
    pub ttl_ms: u64,
    pub renew_by: DateTime<Utc>,
    pub state: LeaseState,
    pub clock_tolerance_ms: u64,
    pub authorizing_operation: String,
    pub actor: String,
    pub principal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub id: String,
    pub kind: WorkspaceKind,
    pub labels: Labels,
    pub observed_at: DateTime<Utc>,
    pub state: WorkspaceState,
    /// How the row came to exist (ADR 0035), read-only: an adopted workspace's directory is the
    /// operator's, and destroy forgets the record without removing it.
    pub origin: WorkspaceOrigin,
    /// The directory under the workspace root this workspace is served from, read-only.
    pub root_name: RootName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<StorageUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<LeaseObservation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkspaceKind {
    #[serde(rename = "workspace")]
    Workspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileMode {
    File,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileReadQuery {
    pub mode: FileMode,
    #[serde(default)]
    pub offset: Option<u64>,
    #[serde(default)]
    pub limit_bytes: Option<u64>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit_items: Option<u32>,
}

impl FileReadQuery {
    /// Validates that only the fields selected by `mode` are present.
    ///
    /// # Errors
    ///
    /// Returns [`WireValidationError::InvalidQueryShape`] for a mixed or incomplete shape.
    pub fn validate_shape(&self) -> Result<(), WireValidationError> {
        match self.mode {
            FileMode::File
                if self.offset.is_some()
                    && self.limit_bytes.is_some()
                    && self.cursor.is_none()
                    && self.limit_items.is_none() =>
            {
                Ok(())
            }
            FileMode::Directory
                if self.offset.is_none()
                    && self.limit_bytes.is_none()
                    && self.limit_items.is_some() =>
            {
                Ok(())
            }
            _ => Err(WireValidationError::InvalidQueryShape),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Base64Content {
    pub encoding: Base64Encoding,
    pub data: String,
}

impl Base64Content {
    /// Decodes the closed base64 content envelope.
    ///
    /// # Errors
    ///
    /// Returns [`WireValidationError::InvalidBase64`] when `data` is not standard base64.
    pub fn decode(&self) -> Result<Vec<u8>, WireValidationError> {
        base64::engine::general_purpose::STANDARD
            .decode(&self.data)
            .map_err(|_| WireValidationError::InvalidBase64)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Base64Encoding {
    #[serde(rename = "base64")]
    Base64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileWriteInput {
    pub content: Base64Content,
}

/// Expected state of a path before a guarded mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExpectedFileState {
    /// The destination must not exist.
    Absent,
    /// The destination must be a regular file with this complete-content digest.
    Sha256 { sha256: String },
}

impl ExpectedFileState {
    /// Validates the closed lowercase SHA-256 representation.
    ///
    /// # Errors
    ///
    /// Returns [`WireValidationError::InvalidDigest`] for a malformed digest.
    pub fn validate(&self) -> Result<(), WireValidationError> {
        match self {
            Self::Absent => Ok(()),
            Self::Sha256 { sha256 } if valid_sha256(sha256) => Ok(()),
            Self::Sha256 { .. } => Err(WireValidationError::InvalidDigest),
        }
    }
}

/// Complete-file compare-and-set replacement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileReplaceInput {
    pub content: Base64Content,
    pub expected: ExpectedFileState,
    #[serde(default)]
    pub create_parents: bool,
}

impl FileReplaceInput {
    /// Checks `content.data` against the two lengths its schema publishes: at most
    /// [`MAX_FILE_CONTENT_BASE64_CHARS_BELOW_FILE_LIMIT`] characters, or exactly
    /// [`MAX_FILE_CONTENT_BASE64_CHARS`] ending `==`, which is a file of exactly
    /// [`MAX_FILE_BYTES`].
    ///
    /// # Errors
    ///
    /// Returns [`WireValidationError::FileTextBounds`] for data of any other length or ending.
    pub fn validate_text_bounds(&self) -> Result<(), WireValidationError> {
        // The lengths are compared in bytes. Canonical base64 is ASCII, where a byte is a
        // character; data in any other alphabet is longer in bytes than in characters, so none
        // over the published length passes here, and the published pattern refuses all of it.
        let data = &self.content.data;
        if data.len() <= MAX_FILE_CONTENT_BASE64_CHARS_BELOW_FILE_LIMIT
            || (data.len() == MAX_FILE_CONTENT_BASE64_CHARS && data.ends_with("=="))
        {
            Ok(())
        } else {
            Err(WireValidationError::FileTextBounds)
        }
    }
}

/// Whether `text` is within [`MAX_FILE_TEXT_CHARS`], counted in characters as JSON Schema's
/// `maxLength` counts them.
fn within_file_text_bound(text: &str) -> bool {
    // A character is at least one byte, so a text within the bound in bytes needs no count.
    text.len() <= MAX_FILE_TEXT_CHARS || text.chars().count() <= MAX_FILE_TEXT_CHARS
}

/// Matching policy for one textual replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextMatchPolicy {
    Exact,
    LineWhitespaceNormalized,
}

/// One compare-and-set textual replacement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileEditInput {
    pub expected_sha256: String,
    pub old_text: String,
    pub new_text: String,
    pub match_policy: TextMatchPolicy,
}

impl FileEditInput {
    /// Checks `old_text` and `new_text` against the length their schema publishes.
    ///
    /// # Errors
    ///
    /// Returns [`WireValidationError::FileTextBounds`] when either holds more than
    /// [`MAX_FILE_TEXT_CHARS`] characters.
    pub fn validate_text_bounds(&self) -> Result<(), WireValidationError> {
        if within_file_text_bound(&self.old_text) && within_file_text_bound(&self.new_text) {
            Ok(())
        } else {
            Err(WireValidationError::FileTextBounds)
        }
    }
}

/// One line-based patch edit, addressed against the original file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LinePatchEdit {
    InsertBefore {
        line: u32,
        text: String,
    },
    InsertAfter {
        line: u32,
        text: String,
    },
    ReplaceRange {
        start_line: u32,
        end_line: u32,
        text: String,
    },
    DeleteRange {
        start_line: u32,
        end_line: u32,
    },
}

/// Compare-and-set line patch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilePatchInput {
    pub expected_sha256: String,
    pub edits: Vec<LinePatchEdit>,
}

impl FilePatchInput {
    /// Checks the `text` of every edit against the length its schema publishes.
    ///
    /// # Errors
    ///
    /// Returns [`WireValidationError::FileTextBounds`] when one holds more than
    /// [`MAX_FILE_TEXT_CHARS`] characters.
    pub fn validate_text_bounds(&self) -> Result<(), WireValidationError> {
        let within = self.edits.iter().all(|edit| match edit {
            LinePatchEdit::InsertBefore { text, .. }
            | LinePatchEdit::InsertAfter { text, .. }
            | LinePatchEdit::ReplaceRange { text, .. } => within_file_text_bound(text),
            LinePatchEdit::DeleteRange { .. } => true,
        });
        if within {
            Ok(())
        } else {
            Err(WireValidationError::FileTextBounds)
        }
    }
}

/// Directory creation request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryCreateInput {
    #[serde(default)]
    pub parents: bool,
}

/// Atomic path move request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathMoveInput {
    pub destination: String,
    #[serde(default)]
    pub create_parents: bool,
}

/// Bounded unified diff returned by textual mutations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnifiedDiff {
    pub text: String,
    pub truncated: bool,
    pub binary: bool,
}

impl UnifiedDiff {
    /// Cuts `text` to its longest prefix that ends between two characters, occupies at most
    /// `json_bytes` bytes inside a JSON string, every escape counted, and holds at most
    /// `max_chars` characters. Sets `truncated` when anything was dropped, and changes nothing
    /// otherwise.
    ///
    /// This is the one cut of a diff: the code that builds a diff holds it to
    /// [`MAX_FILE_DIFF_TEXT_CHARS`] with it, and [`FileMutationResult::fit_json_bytes`] holds a
    /// result to what its caller can record with it.
    pub fn cut_text(&mut self, json_bytes: usize, max_chars: usize) {
        let fitting = json_text_prefix(&self.text, json_bytes, max_chars);
        if fitting < self.text.len() {
            self.text.truncate(fitting);
            self.truncated = true;
        }
    }
}

/// The bytes one character of a string occupies in compact JSON as this crate's serializer
/// writes it: two for a quote, a backslash and the five short escapes, six for any other control
/// character (`\u00XX`), and the character's own UTF-8 bytes otherwise, outside the basic plane
/// too. `the_json_cost_counted_for_every_character_is_what_the_result_serializer_writes` holds
/// this to the serializer.
const fn json_char_bytes(character: char) -> usize {
    match character {
        '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
        '\u{0}'..='\u{1f}' => 6,
        _ => character.len_utf8(),
    }
}

/// The length in bytes of the longest prefix of `text` that ends between two characters, costs at
/// most `json_bytes` bytes inside a JSON string and holds at most `max_chars` characters.
fn json_text_prefix(text: &str, json_bytes: usize, max_chars: usize) -> usize {
    let mut cost = 0_usize;
    for (count, (offset, character)) in text.char_indices().enumerate() {
        cost = cost.saturating_add(json_char_bytes(character));
        if count >= max_chars || cost > json_bytes {
            return offset;
        }
    }
    text.len()
}

/// Result of one guarded file mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileMutationResult {
    pub kind: FileKind,
    pub workspace: String,
    pub path: String,
    pub size: u64,
    pub before_sha256: Option<String>,
    pub after_sha256: String,
    pub atomic_replacement: bool,
    pub diff: UnifiedDiff,
    pub observed_at: DateTime<Utc>,
}

impl FileMutationResult {
    /// The bytes the result of a change to `path` in `workspace` occupies as compact JSON when
    /// its diff text is empty and every other member is as wide as it can be: a size of twenty
    /// digits, both digests present, `false` where a boolean may be either, and an observation
    /// time with nanoseconds. No result for this workspace and path is wider apart from its diff
    /// text, and the figure depends on nothing the file holds.
    ///
    /// A caller that can record at most some number of bytes for a result decides with this,
    /// before it dispatches the change to any driver, whether a result can fit at all; when one
    /// can, [`FileMutationResult::fit_json_bytes`] makes the driver's answer fit.
    #[must_use]
    pub fn widest_json_bytes(workspace: &str, path: &str) -> usize {
        Self {
            kind: FileKind::File,
            workspace: workspace.to_owned(),
            path: path.to_owned(),
            size: u64::MAX,
            before_sha256: Some("0".repeat(64)),
            after_sha256: "0".repeat(64),
            atomic_replacement: false,
            diff: UnifiedDiff {
                text: String::new(),
                truncated: false,
                binary: false,
            },
            observed_at: DateTime::from_timestamp_nanos(999_999_999),
        }
        .json_bytes()
    }

    /// Holds this result to `result_json_bytes` bytes of compact JSON, and its diff text to
    /// [`MAX_FILE_DIFF_TEXT_CHARS`], the length its schema publishes: the diff text is cut
    /// ([`UnifiedDiff::cut_text`]) and marked `truncated` when the result is over either, and
    /// nothing changes when it is within both.
    ///
    /// Only the diff text is cut. The result then fits whenever the bound admits
    /// [`FileMutationResult::widest_json_bytes`] of its workspace and path, which is what the
    /// caller decided before the change was dispatched.
    pub fn fit_json_bytes(&mut self, result_json_bytes: u64) {
        let bound = usize::try_from(result_json_bytes).unwrap_or(usize::MAX);
        let text_json_bytes = self
            .diff
            .text
            .chars()
            .map(json_char_bytes)
            .fold(0_usize, usize::saturating_add);
        // What the result occupies apart from its diff text. A cut never widens it: it sets
        // `truncated`, and `true` is no longer than `false`.
        let fixed = self.json_bytes().saturating_sub(text_json_bytes);
        self.diff
            .cut_text(bound.saturating_sub(fixed), MAX_FILE_DIFF_TEXT_CHARS);
    }

    /// The bytes this result occupies as compact JSON, every escape counted: what the operation
    /// ledger records for it and what the daemon answers. Should serialization ever fail, the
    /// answer is `usize::MAX`, which fits no bound.
    #[must_use]
    pub fn json_bytes(&self) -> usize {
        struct Count(usize);
        impl std::io::Write for Count {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0 = self.0.saturating_add(bytes.len());
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut count = Count(0);
        serde_json::to_writer(&mut count, self).map_or(usize::MAX, |()| count.0)
    }
}

/// V2 file read slice with a digest of the complete file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DigestedFileSlice {
    pub kind: FileKind,
    pub workspace: String,
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub offset: u64,
    pub returned_bytes: u64,
    pub next_offset: u64,
    pub eof: bool,
    pub content: Base64Content,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct EmptyInput {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileSlice {
    pub kind: FileKind,
    pub workspace: String,
    pub path: String,
    pub offset: u64,
    pub returned_bytes: u64,
    pub next_offset: u64,
    pub eof: bool,
    pub content: Base64Content,
    pub observed_at: DateTime<Utc>,
}

/// The response header naming how many entries a directory page or a workspace tree omitted
/// because the wire cannot name them (ADR 0043): a FIFO, socket or device, or a name that is not
/// UTF-8. Its value is a decimal count of at least 1; it is absent when nothing was omitted. It is
/// a header and not a body member because [`DirectoryPage`] and [`WorkspaceTree`] are closed, and
/// it is distinct from [`WorkspaceTree::truncated`], which answers either cause; a tree that is
/// truncated without this header reached its item limit only.
pub const OMITTED_ENTRIES_HEADER: &str = "x-b10x-omitted-entries";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryPage {
    pub kind: DirectoryKind,
    pub workspace: String,
    pub path: String,
    pub items: Vec<DirectoryEntry>,
    pub next_cursor: Option<String>,
    pub observed_at: DateTime<Utc>,
}

/// Bounded recursive workspace-tree query. Hidden path components are omitted unless requested.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTreeQuery {
    #[serde(default = "default_tree_limit")]
    pub limit_items: u32,
    #[serde(default)]
    pub include_hidden: bool,
}

const fn default_tree_limit() -> u32 {
    MAX_LIST_ITEMS
}

impl WorkspaceTreeQuery {
    /// Validates the closed recursive-list bound.
    ///
    /// # Errors
    ///
    /// Returns [`WireValidationError::InvalidQueryShape`] when the requested limit is zero or
    /// exceeds the protocol maximum.
    pub fn validate(&self) -> Result<(), WireValidationError> {
        if self.limit_items == 0 || self.limit_items > MAX_LIST_ITEMS {
            return Err(WireValidationError::InvalidQueryShape);
        }
        Ok(())
    }
}

/// One root-relative entry from a descriptor-confined recursive walk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTreeEntry {
    pub path: String,
    pub kind: DirectoryEntryKind,
    pub size: Option<u64>,
}

/// Deterministically path-sorted bounded recursive tree observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTree {
    pub workspace: String,
    pub items: Vec<WorkspaceTreeEntry>,
    /// The tree is incomplete: the walk reached `limit_items` with entries left, or omitted an entry
    /// it cannot name. [`OMITTED_ENTRIES_HEADER`] tells the two causes apart (ADR 0043).
    pub truncated: bool,
    pub observed_at: DateTime<Utc>,
}

/// Full-file Git baseline read bounded before any content is returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitBaselineFileQuery {
    pub max_bytes: u64,
}

impl GitBaselineFileQuery {
    /// Validates the non-zero protocol byte ceiling.
    ///
    /// # Errors
    ///
    /// Returns [`WireValidationError::InvalidQueryShape`] when the requested ceiling is zero or
    /// larger than the public per-observation I/O bound.
    pub fn validate(&self) -> Result<(), WireValidationError> {
        if self.max_bytes == 0 || self.max_bytes > MAX_IO_BYTES {
            return Err(WireValidationError::InvalidQueryShape);
        }
        Ok(())
    }
}

/// One regular file read from the immutable commit recorded when the Git workspace was installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitBaselineFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub content: Base64Content,
}

/// Baseline lookup result. `file: null` is a proved absence at `commit`, not a worktree lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitBaselineFileResult {
    pub workspace: String,
    pub commit: String,
    pub file: Option<GitBaselineFile>,
    pub observed_at: DateTime<Utc>,
}

/// Bounds for one path-sorted comparison of the working tree against its materialized commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitChangesQuery {
    pub max_files: u32,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
}

impl GitChangesQuery {
    /// Validates all three non-zero public observation bounds.
    ///
    /// # Errors
    ///
    /// Returns [`WireValidationError::InvalidQueryShape`] when an item or byte ceiling is zero or
    /// exceeds the corresponding public protocol maximum.
    pub fn validate(&self) -> Result<(), WireValidationError> {
        if self.max_files == 0
            || self.max_files > MAX_LIST_ITEMS
            || self.max_file_bytes == 0
            || self.max_file_bytes > MAX_IO_BYTES
            || self.max_total_bytes == 0
            || self.max_total_bytes > MAX_IO_BYTES
        {
            return Err(WireValidationError::InvalidQueryShape);
        }
        Ok(())
    }
}

/// Git's observed relation between one path and the immutable materialization baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitChangeStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Untracked,
    Conflicted,
}

/// One Git-side path record. `oid` is absent when the side is an un-hashed worktree file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitChangeSide {
    pub path: String,
    pub mode: u32,
    pub size: u64,
    pub oid: Option<String>,
}

/// One bounded Git change with its baseline/current path records and optional textual patch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitChange {
    pub status: GitChangeStatus,
    pub baseline: Option<GitChangeSide>,
    pub current: Option<GitChangeSide>,
    pub patch: UnifiedDiff,
}

/// Deterministic bounded change set against the exact materialized commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitChangeSet {
    pub workspace: String,
    pub commit: String,
    pub items: Vec<GitChange>,
    pub returned_bytes: u64,
    pub truncated: bool,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FileReadResult {
    File(FileSlice),
    Directory(DirectoryPage),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileKind {
    #[serde(rename = "file")]
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DirectoryKind {
    #[serde(rename = "directory")]
    Directory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DirectoryEntryKind {
    File,
    Directory,
    Symlink,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryEntry {
    pub name: String,
    pub kind: DirectoryEntryKind,
    pub size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileObservation {
    pub kind: FileKind,
    pub workspace: String,
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub atomic_replacement: bool,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileAbsence {
    pub kind: FileKind,
    pub workspace: String,
    pub path: String,
    pub absent: bool,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceAbsence {
    pub kind: WorkspaceKind,
    pub id: String,
    pub absent: bool,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecAbsence {
    pub kind: ExecKind,
    pub id: String,
    pub absent: bool,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMode {
    None,
    Aperture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SandboxProfile {
    #[serde(rename = "workspace")]
    Workspace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfinementRequest {
    pub capability_snapshot: String,
    pub network: NetworkMode,
    /// The operator-declared aperture this start selects, by name (ADR 0013).
    ///
    /// A name and never a destination, at any depth, in any field: configuration owns reach and a
    /// request only selects among what configuration already permitted. Absent is the default and
    /// the floor — `--unshare-net` and no interface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aperture: Option<String>,
    /// Several operator-declared apertures this start selects, by name (design 26 § 2).
    ///
    /// Two to [`MAX_EGRESS_APERTURES`] distinct names, each under the rules `aperture` has; one
    /// name is written as `aperture`, and naming both is refused. Empty on every existing
    /// consumer, and skipped when empty, so an unchanged start hashes as it always did. An
    /// explicit empty list therefore reads as an absent one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apertures: Vec<String>,
    /// The name of the socket a selected local endpoint relays to, in the directory the operator
    /// declared (ADR 0054 decision 3). Absent: the run's own id. Checked by
    /// [`valid_local_endpoint_key`]; a key while no local endpoint is selected is refused
    /// [`EXEC_LOCAL_ENDPOINT_KEY_WITHOUT_ENDPOINT`]. Skipped when absent, so an unchanged start
    /// hashes as it always did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_endpoint_key: Option<String>,
    pub profile: SandboxProfile,
    #[serde(rename = "require")]
    pub required: bool,
    /// The confinement families and properties this start requires (design 30 § 4.4, ADR 0048
    /// D4). Checked after `exec.capability-stale` and before every field-specific check; absent
    /// behaves exactly as before the member existed, and is skipped, so an unchanged start hashes
    /// as it always did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<ConfinementRequires>,
    /// The executable allow-list (design 37 § 2): the run executes its program and what these
    /// entries admit, and nothing else (design 35 § 4). Absent is no list, and is skipped, so an
    /// unchanged start hashes as it always did; `null` is refused when the start is read. A
    /// present list is checked by [`validate_exec_lists`], and a present, empty one is refused
    /// [`EXEC_SANDBOX_EXEC_SUBPATHS_EMPTY`] (design 37 § 3).
    #[serde(
        default,
        deserialize_with = "present_list",
        skip_serializing_if = "Option::is_none"
    )]
    pub exec_subpaths: Option<Vec<String>>,
    /// The executable deny-list (design 37 § 2): what these entries name does not execute, and a
    /// denied path wins (design 35 § 8). Skipped when empty, so an explicit empty list reads as
    /// an absent one, as `apertures` does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exec_denied_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppliedConfinement {
    pub capability_snapshot: String,
    /// The cgroup the adapter applied, present exactly when it applied one (design 30 § 4.5,
    /// ADR 0048 D5). No value is invented for an adapter that applies none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup: Option<String>,
    pub filesystem: AppliedFilesystem,
    pub network: AppliedNetwork,
    pub profile: SandboxProfile,
    /// Effective access to the adopted workspace (ADR 0023).
    #[serde(default, skip_serializing_if = "WorkspaceAccess::is_read_write")]
    pub workspace_access: WorkspaceAccess,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capsule: Option<AppliedExecutionCapsule>,
    /// Every declared host root that was mounted (ADR 0010).
    ///
    /// Reported rather than inferred. Unlike a capsule there is no manifest and no digest here —
    /// hashing a package registry on every exec is not a thing anybody would run twice — so what
    /// substrate can guarantee is narrower: that this directory was mounted read-only at this
    /// point. **What cannot be verified must at least be visible**, and this is where it is
    /// visible.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_roots: Vec<ReadOnlyRoot>,
    /// Every declared host file that was bound read-only (ADR 0033), listed as roots are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_files: Vec<ReadOnlyFile>,
    /// Every secret slot that was placed, by name and descriptor (ADR 0012).
    ///
    /// An auditor sees that this run held `vendor_api_key` and where it arrived, and never what was
    /// in it. Applied, not requested: this is the record of what the driver actually placed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_slots: Vec<SecretSlotRequest>,
    /// The working directory the program started in, when the start named one (design 26 § 1).
    ///
    /// Absent means `/workspace`, as for every run before the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    /// Every writable root that was bound, with what it resolved to (ADR 0038 decision 6).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writable_roots: Vec<AppliedWritableRoot>,
    /// The start's `sandbox.requires`, echoed when it carried one: these were checked and held
    /// (design 30 § 4.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<ConfinementRequires>,
    /// The start's `sandbox.exec_subpaths`, echoed exactly when it named an allow-list, in the
    /// request's order and spelling (design 37 § 4). No place an entry resolved to is published.
    #[serde(
        default,
        deserialize_with = "present_list",
        skip_serializing_if = "Option::is_none"
    )]
    pub exec_subpaths: Option<Vec<String>>,
    /// The start's `sandbox.exec_denied_paths`, echoed exactly when it named a deny entry
    /// (design 37 § 4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exec_denied_paths: Vec<String>,
    /// The image the run was bound on, the digest the store observed (ADR 0055 decision 8).
    /// Present exactly when the start named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageRef>,
}

/// A writable mount outside `/workspace` a start asks for (ADR 0038), a closed union of two kinds.
///
/// A request never carries a host path: a host root is named, and a Git root is a workspace the
/// caller already holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WritableRoot {
    /// An operator-declared host directory, by name (ADR 0038 decision 2).
    Host(WritableHostRoot),
    /// A second workspace created from a Git source (ADR 0038 decision 3).
    Git(WritableGitRoot),
}

/// `{"host": <root name>, "mount": <sandbox path>}` (ADR 0038 decision 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WritableHostRoot {
    /// The declared name, in the root-name set ([`is_root_name`]).
    pub host: String,
    /// Where it appears inside, absolute and canonical.
    pub mount: String,
}

/// `{"workspace": <workspace id>, "mount": <sandbox path>}` (ADR 0038 decision 3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WritableGitRoot {
    /// The Git checkout workspace, `ws_` and its identifier.
    pub workspace: String,
    /// Where it appears inside, absolute and canonical.
    pub mount: String,
}

impl WritableRoot {
    /// Where the root appears inside the sandbox.
    #[must_use]
    pub fn mount(&self) -> &str {
        match self {
            Self::Host(root) => &root.mount,
            Self::Git(root) => &root.mount,
        }
    }
}

/// One writable root as it was bound (ADR 0038 decision 6): its kind, its name or workspace id,
/// the host path it resolved to, and its mount.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum AppliedWritableRoot {
    /// A declared host root.
    Host {
        name: String,
        host_path: String,
        mount: String,
    },
    /// A Git checkout workspace.
    Git {
        workspace: String,
        host_path: String,
        mount: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppliedFilesystem {
    #[serde(rename = "workspace-rw-system-ro")]
    WorkspaceReadWriteSystemReadOnly,
    #[serde(rename = "workspace-rw-capsule-ro-system-ro")]
    WorkspaceReadWriteCapsuleReadOnlySystemReadOnly,
}

/// Write authority granted inside the adopted workspace (ADR 0023).
///
/// The default is the historical whole-workspace read-write behavior. Keeping it the default and
/// omitting it from serialized requests preserves every request emitted before this capability.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case", deny_unknown_fields)]
pub enum WorkspaceAccess {
    /// The complete workspace is writable.
    #[default]
    ReadWrite,
    /// No workspace path is writable.
    ReadOnly,
    /// Only the named workspace-relative directories are writable.
    Scoped { writable_subtrees: Vec<String> },
}

impl WorkspaceAccess {
    /// Whether this is the backwards-compatible whole-workspace mode.
    #[must_use]
    pub fn is_read_write(&self) -> bool {
        matches!(self, Self::ReadWrite)
    }

    /// The exact scoped directories, or none for the two unscoped modes.
    #[must_use]
    pub fn writable_subtrees(&self) -> Option<&[String]> {
        match self {
            Self::Scoped { writable_subtrees } => Some(writable_subtrees),
            Self::ReadWrite | Self::ReadOnly => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppliedExecutionCapsule {
    pub manifest_sha256: String,
    pub entrypoint: String,
    pub mount: String,
    pub file_count: u32,
    pub total_bytes: u64,
}

/// What the network actually was, reported and never inferred (ADR 0013).
///
/// `"none"` is the floor and stays a bare string, so every 0.4.0 and 0.5.0 reader keeps parsing
/// every run that used no aperture. An applied aperture is an object, because "which aperture, to
/// what address, by what mechanism, and how many bytes" are four separate observations and a
/// reader that only has the name cannot audit any of the other three.
///
/// A start that listed several apertures (design 26 § 2) gets the third form, an array with one
/// applied aperture per listed name, in the order listed, each stating where it listened. A start
/// that named one `aperture` keeps the single object, without `listen`, so no `0.20.0` reader's
/// record changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "AppliedNetworkRepr", into = "AppliedNetworkRepr")]
pub enum AppliedNetwork {
    None,
    Aperture(AppliedAperture),
    Apertures(Vec<AppliedAperture>),
}

/// The serialized shape of [`AppliedNetwork`]: a bare `"none"`, the applied-aperture object, or an
/// array of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum AppliedNetworkRepr {
    None(AppliedNoNetwork),
    Aperture(AppliedAperture),
    Apertures(Vec<AppliedAperture>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum AppliedNoNetwork {
    #[serde(rename = "none")]
    None,
}

impl From<AppliedNetworkRepr> for AppliedNetwork {
    fn from(value: AppliedNetworkRepr) -> Self {
        match value {
            AppliedNetworkRepr::None(AppliedNoNetwork::None) => Self::None,
            AppliedNetworkRepr::Aperture(aperture) => Self::Aperture(aperture),
            AppliedNetworkRepr::Apertures(apertures) => Self::Apertures(apertures),
        }
    }
}

impl From<AppliedNetwork> for AppliedNetworkRepr {
    fn from(value: AppliedNetwork) -> Self {
        match value {
            AppliedNetwork::None => Self::None(AppliedNoNetwork::None),
            AppliedNetwork::Aperture(aperture) => Self::Aperture(aperture),
            AppliedNetwork::Apertures(apertures) => Self::Apertures(apertures),
        }
    }
}

/// The aperture a run actually got: name, pinned destination, mechanism and bytes (ADR 0013).
///
/// `destination` is the address the forwarder dialled, not the configured host string. Both exist
/// because they can differ and `docs/design/04-security-and-isolation.md` matches on the resolved
/// one; a reader auditing where a credential was spent needs the resolved one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppliedAperture {
    pub mode: ApertureMode,
    /// The operator-declared name the request selected.
    pub name: String,
    /// The pinned `address:port` the forwarder dialled, resolved once at declaration.
    pub destination: String,
    pub mechanism: ApertureMechanism,
    /// What crossed, counted where the bytes are: in the forwarder and nowhere else.
    pub bytes: ApertureBytes,
    /// The declared ceiling this run ran under, over both directions summed (ADR 0014).
    ///
    /// Absent is the shape every `0.7.0` reader already parses: an aperture declared without the
    /// term reports exactly what it reported before the term existed. Present, it is what `bytes`
    /// was measured against, so a reader auditing a stopped run does not have to go and find the
    /// deployment's argv to know why it stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    /// The loopback `address:port` the forwarder listened on inside the run (design 26 § 2).
    ///
    /// Present on the elements of the array form: the n-th listed aperture listens on
    /// `127.0.0.n`. A single TCP `aperture` keeps the record it always had, without this member;
    /// a single local endpoint states it (ADR 0054 decision 8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
    /// The name of the socket a local endpoint relayed to in its declared directory: the start's
    /// `sandbox.local_endpoint_key`, else the run's id (ADR 0054 decision 8). Present exactly for
    /// [`ApertureMechanism::LocalEndpointForwarder`]; never a host path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApertureMode {
    #[serde(rename = "aperture")]
    Aperture,
}

/// How the aperture was installed, named rather than assumed: a client that
/// reads this is reading an observation, not selecting an implementation (invariant 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApertureMechanism {
    /// A per-run forwarder listening inside the run's own network namespace
    /// (`docs/design/10-destination-bound-egress.md` § 4 option (c)).
    #[serde(rename = "loopback-forwarder")]
    LoopbackForwarder,
    /// The same listener, relayed to a Unix socket in an operator-declared directory, named by
    /// the start's key or the run's id (ADR 0054).
    #[serde(rename = "local-endpoint-forwarder")]
    LocalEndpointForwarder,
}

/// Byte accounting for one applied aperture, from the only place that sees the bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApertureBytes {
    /// Bytes the confined process sent towards the pinned destination.
    pub to_destination: u64,
    /// Bytes the pinned destination sent back.
    pub from_destination: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecEnvironment {
    pub allow: Vec<BaselineEnvironment>,
    pub set: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum BaselineEnvironment {
    #[serde(rename = "LANG")]
    Lang,
    #[serde(rename = "LC_ALL")]
    LcAll,
    #[serde(rename = "PATH")]
    Path,
    #[serde(rename = "TERM")]
    Term,
    #[serde(rename = "TZ")]
    Tz,
}

impl BaselineEnvironment {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lang => "LANG",
            Self::LcAll => "LC_ALL",
            Self::Path => "PATH",
            Self::Term => "TERM",
            Self::Tz => "TZ",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecLimits {
    pub timeout_ms: u64,
    pub output_bytes: u64,
    pub processes: u32,
    pub memory_bytes: u64,
    /// Cumulative CPU-time budget across the complete execution cgroup, not a rate or share.
    pub cpu_millis: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionCapsuleFileRole {
    Runtime,
    Configuration,
    Hook,
    ProtocolSidecar,
}

impl ExecutionCapsuleFileRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::Configuration => "configuration",
            Self::Hook => "hook",
            Self::ProtocolSidecar => "protocol-sidecar",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionCapsuleFile {
    pub path: String,
    pub role: ExecutionCapsuleFileRole,
    pub executable: bool,
    pub sha256: String,
    pub content: Base64Content,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionCapsuleInput {
    pub manifest_sha256: String,
    pub entrypoint: String,
    pub files: Vec<ExecutionCapsuleFile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionCapsuleValidation {
    pub file_count: u32,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecStartInput {
    pub workspace: String,
    pub argv: Vec<String>,
    pub env: ExecEnvironment,
    pub sandbox: ConfinementRequest,
    pub limits: ExecLimits,
    pub wait: bool,
    /// Effective write authority requested for `/workspace` (ADR 0023).
    #[serde(default, skip_serializing_if = "WorkspaceAccess::is_read_write")]
    pub workspace_access: WorkspaceAccess,
    #[serde(
        default,
        deserialize_with = "present_storage_limit",
        skip_serializing_if = "Option::is_none"
    )]
    pub scratch: Option<StorageLimit>,
    #[serde(
        default,
        deserialize_with = "distinct_measurements",
        skip_serializing_if = "BTreeSet::is_empty"
    )]
    pub measurements: BTreeSet<ExecMeasurement>,
    /// Host directories admitted read-only inside this process (ADR 0010).
    ///
    /// Empty on every existing consumer, and empty is what keeps the isolation verified from
    /// inside a sandbox exactly as it was: nothing outside `/usr`, `/bin`, `/lib`, `/lib64` and the
    /// workspace is reachable. A root is how a caller brings a closure **in** — a toolchain, a
    /// package registry — for a process that still has no network to fetch one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_roots: Vec<ReadOnlyRoot>,
    /// Single host files admitted read-only inside this process (ADR 0033).
    ///
    /// One program or one configuration file, without the directory around it. Empty on every
    /// existing consumer, and skipped when empty, so an unchanged start hashes as it always did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_files: Vec<ReadOnlyFile>,
    /// Operator-declared credentials this start wants, and the descriptors they must arrive at
    /// (ADR 0012).
    ///
    /// A name and a number each; never a value, a path or a length. Absent on every existing
    /// consumer, and absent is what keeps the ledger hash of an unchanged start unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_slots: Vec<SecretSlotRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capsule: Option<ExecutionCapsuleInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_ttl_ms: Option<u64>,
    /// The sandbox path the program starts in (design 26 § 1).
    ///
    /// Absent means `/workspace`, as every start before `0.21.0` ran. When present it is absolute,
    /// lexically normal, at most [`MAX_WORKDIR_BYTES`] bytes, and at or beneath a mount this start
    /// places ([`validate_workdir`]). Skipped when absent, so an unchanged start hashes as it
    /// always did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    /// Writable mounts outside `/workspace`: named host roots and Git checkouts (ADR 0038).
    ///
    /// At most [`MAX_WRITABLE_ROOTS`], checked by [`validate_writable_roots`] and admitted by
    /// [`admit_writable_roots`]. Empty on every existing consumer, and skipped when empty, so an
    /// unchanged start hashes as it did under `0.21.0`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writable_roots: Vec<WritableRoot>,
    /// The image whose unpacked tree the run sees in place of the host's system paths (ADR 0055
    /// decision 7), named by its digest. Skipped when absent, so an unchanged start hashes as it
    /// did under `0.30.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecMeasurement {
    ResourceUsage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Signal {
    Int,
    Term,
    Kill,
}

impl Signal {
    pub const fn number(self) -> i32 {
        match self {
            Self::Int => 2,
            Self::Term => 15,
            Self::Kill => 9,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecSignalInput {
    pub signal: Signal,
    pub grace_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecState {
    Accepted,
    Running,
    Exited,
    Cancelled,
    Expired,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecExit {
    pub code: Option<u8>,
    pub signal: Option<Signal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exec {
    /// Present exactly when terminal capture was intentionally disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unrecorded_output: Option<UnrecordedOutput>,
    pub id: String,
    pub kind: ExecKind,
    pub workspace: String,
    pub state: ExecState,
    pub observed_at: DateTime<Utc>,
    pub requested: ConfinementRequest,
    pub applied: Option<AppliedConfinement>,
    pub exit: Option<ExecExit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ExecUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<LeaseObservation>,
    /// The named bound that ended this run, when one did (ADR 0014).
    ///
    /// `state` says a run was stopped; before this field nothing said by what. A timeout, a CPU
    /// budget and a client cancel are all `cancelled` and stay that way — naming them here is a
    /// later change with its own vectors. The declared aperture byte ceiling is this field's only
    /// user, and a run that hit no bound carries nothing, so every observation a `0.7.0` reader
    /// already parses is byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<ExecRefusal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum ExecUsage {
    Pending {
        observed_at: DateTime<Utc>,
    },
    Observed(ResourceUsage),
    Unavailable {
        observed_at: DateTime<Utc>,
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceUsage {
    pub complete: bool,
    pub observed_at: DateTime<Utc>,
    pub wall_time_us: u64,
    pub cpu_time_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_current_bytes: Option<u64>,
    pub memory_peak_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes_current: Option<u64>,
    pub processes_peak: u64,
    pub process_limit_hits: u64,
    pub memory_oom_kills: u64,
    /// Present exactly when the binding snapshot publishes `exec.resource-usage.block_io: true`;
    /// absent, never zero, on a host whose exec cgroups lack the io controller (ADR 0032).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_read_bytes: Option<u64>,
    /// Present exactly when `io_read_bytes` is (ADR 0032).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_write_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch: Option<StorageUsage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecMetrics {
    pub exec: String,
    pub usage: ExecUsage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MetricsResourceKind {
    Exec,
    Workspace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsQuery {
    pub resource_kind: MetricsResourceKind,
    pub resource_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsStreamQuery {
    pub exec_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "resource_kind", rename_all = "lowercase")]
pub enum MetricsObservation {
    Exec {
        exec: String,
        usage: ExecUsage,
    },
    Workspace {
        workspace: String,
        storage: StorageUsage,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum MetricsStreamFrame {
    Usage { exec: String, usage: ExecUsage },
}

/// The class, code and message of the bound a run was stopped by (ADR 0014).
///
/// The same three fields an [`ErrorDetail`] carries, and deliberately not an `ErrorDetail`: this is
/// an observation of a run that happened, not the failure of a request. There is no `address` —
/// design 10 § 5 row 5 gives the byte ceiling none, because nothing in the request is at fault —
/// and no `retriable`, because whether to run it again is not substrate's claim to make.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecRefusal {
    pub class: ErrorClass,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseRenewInput {
    pub ttl_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventQuery {
    #[serde(default)]
    pub cursor: Option<String>,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    /// Internal commit-effect carrier. Stream and snapshot envelopes bind events to this scope;
    /// the field is deliberately absent from the serialized event value.
    #[serde(skip)]
    pub source_scope: String,
    pub generation: u64,
    pub seq: u64,
    pub resource: String,
    pub resource_kind: String,
    pub transition: String,
    pub observed_at: DateTime<Utc>,
    pub actor: String,
    pub principal: Option<String>,
    pub cause: EventCause,
    pub observation: Value,
}

impl Event {
    /// Validate the correlated event fields before an owner persists or publishes the value.
    ///
    /// The wire schema is a closed union. Keeping this check beside the wire type prevents stores
    /// from independently combining a valid transition with the wrong resource or cause branch.
    ///
    /// # Errors
    ///
    /// Returns [`WireValidationError::InvalidEventShape`] when the transition, resource kind,
    /// cause, or observation do not form one of the protocol's closed event variants.
    pub fn validate_closed_shape(&self) -> Result<(), WireValidationError> {
        let operation_cause = matches!(self.cause, EventCause::Operation { .. });
        let control_cause = matches!(self.cause, EventCause::Control { .. });
        let valid = match self.transition.as_str() {
            "operation.accepted" | "operation.refused" | "operation.failed"
            | "operation.unknown" | "operation.terminal" => {
                self.resource_kind == "operation"
                    && operation_cause
                    && serde_json::from_value::<OperationRecord>(self.observation.clone()).is_ok()
            }
            "workspace.created"
            | "workspace.lease-renewed"
            | "workspace.lease-expiring"
            | "workspace.lease-expired"
            | "workspace.file-written"
            | "workspace.file-deleted"
            | "workspace.destroyed"
            | "workspace.cleanup-failed" => self.resource_kind == "workspace" && operation_cause,
            "exec.accepted"
            | "exec.running"
            | "exec.observed"
            | "exec.exited"
            | "exec.cancelled"
            | "exec.unknown"
            | "exec.lease-renewed"
            | "exec.lease-expiring"
            | "exec.lease-expired"
            | "exec.retired"
            | "exec.cleanup-failed" => self.resource_kind == "exec" && operation_cause,
            "snapshot.created" | "snapshot.refused" => {
                self.resource_kind == "snapshot" && control_cause
            }
            // ADR 0055 decision 8: an image completed, carrying its record, and an image deleted,
            // carrying its absence; each names the image by its digest.
            "image.created" => {
                self.resource_kind == "image"
                    && operation_cause
                    && serde_json::from_value::<Image>(self.observation.clone())
                        .is_ok_and(|image| image.digest == self.resource)
            }
            "image.deleted" => {
                self.resource_kind == "image"
                    && operation_cause
                    && serde_json::from_value::<ImageAbsence>(self.observation.clone())
                        .is_ok_and(|absence| absence.digest == self.resource)
            }
            // ADR 0056 decision 9: the workload variants of the first slice, each carrying the
            // workload's transition and naming it as its resource.
            transition if WORKLOAD_EVENT_TRANSITIONS.contains(&transition) => {
                self.resource_kind == "workload"
                    && operation_cause
                    && serde_json::from_value::<WorkloadTransition>(self.observation.clone())
                        .is_ok_and(|observation| observation.workload == self.resource)
            }
            // ADR 0036 S12: the seven host-process lifecycle variants.
            transition if PROCESS_EVENT_TRANSITIONS.contains(&transition) => {
                self.resource_kind == "process"
                    && operation_cause
                    && serde_json::from_value::<ProcessTransition>(self.observation.clone())
                        .is_ok_and(|observation| observation.process == self.resource)
            }
            _ => false,
        };
        if valid {
            Ok(())
        } else {
            Err(WireValidationError::InvalidEventShape)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum EventCause {
    Operation { operation: String },
    Control { control: EventControl },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventControl {
    #[serde(rename = "reconciliation.snapshot.create")]
    ReconciliationSnapshotCreate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventPage {
    pub source_scope: String,
    pub generation: u64,
    pub items: Vec<Event>,
    pub next_cursor: String,
    pub through_seq: u64,
    pub first_retained_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotMetadata {
    pub id: String,
    pub source_scope: String,
    pub generation: u64,
    pub through_seq: u64,
    pub resume_cursor: String,
    pub item_count: u64,
    pub partitions: SnapshotPartitions,
    pub history: SnapshotHistory,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotPartitions {
    pub workspaces: u64,
    pub execs: u64,
    pub provenance_events: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotHistory {
    pub first_seq: Option<u64>,
    pub through_seq: u64,
    pub item_count: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotItem {
    pub ordinal: u64,
    pub kind: SnapshotItemKind,
    pub id: String,
    pub value: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnapshotItemKind {
    Workspace,
    Exec,
    ProvenanceEvent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotPage {
    pub snapshot: String,
    pub generation: u64,
    pub through_seq: u64,
    pub items: Vec<SnapshotItem>,
    pub next_cursor: Option<String>,
    pub complete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecKind {
    #[serde(rename = "exec")]
    Exec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputStream {
    Stdout,
    Stderr,
}

// The capture selection is generated from spec/sessions, not transcribed.
#[allow(dead_code, clippy::all, clippy::pedantic)]
#[rustfmt::skip]
#[path = "generated/capture.rs"]
mod capture_types;
pub use capture_types::SubstrateSessionsCaptureMode as CaptureMode;
impl Copy for CaptureMode {}
impl Eq for CaptureMode {}
// The enum is generated, so its default cannot be a `#[default]` on the variant.
#[allow(clippy::derivable_impls)]
impl Default for CaptureMode {
    fn default() -> Self {
        Self::Recorded
    }
}
impl CaptureMode {
    pub fn is_recorded(&self) -> bool {
        *self == Self::Recorded
    }
}

/// Decodes an adopt input's root name without the generated decoder's alphabet and length check,
/// so a name outside the set reaches the adopt admission and is refused there at `root_name`
/// with its operation recorded, as the released `workspace-adopt-root-name-out-of-set` vector
/// requires.
fn root_name_unchecked<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<RootName, D::Error> {
    String::deserialize(deserializer).map(RootName)
}

// The image family of ADR 0055, written by hand: no ESS projection declares it.
mod image_types;
pub use image_types::{
    IMAGE_REFUSALS, Image, ImageAbsence, ImageArchiveFacts, ImageChunkInput, ImageChunkResult,
    ImageCreateInput, ImageKind, ImageList, ImageRef, ImageRefusal, ImageState, OCI_IMAGE_REFUSALS,
    image_blob_digest_mismatch_message, image_blob_size_mismatch_message,
    image_digest_mismatch_message, image_refusal, valid_image_digest,
};

// The workload family of ADR 0056, written by hand: no ESS projection declares it.
mod workload_types;
pub use workload_types::{
    MAX_WORKLOAD_ARGV_ITEM_BYTES, MAX_WORKLOAD_ARGV_ITEMS, MAX_WORKLOAD_CWD_BYTES,
    MAX_WORKLOAD_ENV_ITEMS, MAX_WORKLOAD_ENV_VALUE_BYTES, MAX_WORKLOAD_NAME_BYTES,
    MAX_WORKLOAD_USER_ID, WORKLOAD_EVENT_TRANSITIONS, WORKLOAD_REFUSALS, Workload, WorkloadAbsence,
    WorkloadApplied, WorkloadDeployInput, WorkloadDesired, WorkloadExitCause, WorkloadLastExit,
    WorkloadLimits, WorkloadList, WorkloadLogLine, WorkloadLogStream, WorkloadLogs,
    WorkloadObserved, WorkloadRefusal, WorkloadRestart, WorkloadState, WorkloadStop,
    WorkloadStopSignal, WorkloadStopSpec, WorkloadTransition, WorkloadUser, valid_workload_id,
    validate_workload_deploy, workload_backoff_ms, workload_env_name_is_valid, workload_refusal,
};

// The root-name set and the workspace origin are generated from spec/workspaces, not transcribed
// (ADR 0035). The ESS 0.81.0 decoder checks the root name's alphabet and length bound but not
// the leading-`-` rule, so [`is_root_name`] stays the full predicate (spec/workspaces/README.md).
#[allow(dead_code, clippy::all, clippy::pedantic)]
#[rustfmt::skip]
#[path = "generated/workspace.rs"]
mod workspace_types;
pub use workspace_types::SubstrateWorkspacesOrigin as WorkspaceOrigin;
pub use workspace_types::SubstrateWorkspacesRootName as RootName;
impl Copy for WorkspaceOrigin {}
impl Eq for WorkspaceOrigin {}
impl WorkspaceOrigin {
    // `Adopted`: the row was written by `workspace.adopt`; destroy forgets it and leaves the
    // directory. `Created`: the row was written by `workspace.create`; destroy removes the
    // directory it made. Both are generated variants (ESS 0.69 names a variant by its spelling).
    pub fn is_adopted(self) -> bool {
        self == Self::Adopted
    }
    /// The store column spelling, identical to the wire spelling.
    pub fn as_str(self) -> &'static str {
        if self.is_adopted() {
            "adopted"
        } else {
            "created"
        }
    }
}
impl Eq for RootName {}
impl RootName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// Whether this value is a member of the root-name set ([`is_root_name`]).
    pub fn is_valid(&self) -> bool {
        is_root_name(&self.0)
    }
}
impl From<&str> for RootName {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Whether `name` is a member of the root-name set (ADR 0035 decision 1): ASCII alphanumerics,
/// `_` and `-`, 1 to [`MAX_ROOT_NAME_BYTES`] bytes, no leading `-`. The set has no `.`, so a root
/// name never names a hidden entry, a `.substrate-*` service directory, `.` or `..`, and has no
/// `/` or NUL, so it is always exactly one path component. The host's `validate_root_name` and the
/// daemon's adopt admission both call this one predicate.
pub fn is_root_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ROOT_NAME_BYTES
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

// The host-process wire types (ADR 0036 S1-S7 and S11) are generated from spec/host-processes, not
// transcribed: `spec/host-processes/wire.yaml` declares them and `cargo xtask check-ess` holds this
// file to its regenerated bytes. ESS generates structure only. Every bound is a runtime obligation
// stated by the constants below, and absence is `ProcessPresence::Absent`, never a zero.
#[allow(dead_code, clippy::all, clippy::pedantic)]
#[rustfmt::skip]
#[path = "generated/host_process.rs"]
mod host_process_types;
pub use host_process_types::{
    Confinement as ProcessConfinement, ConfinementProfile as ProcessProfile,
    Deadline as ProcessDeadlineSource, EndedBy as ProcessEndedBy, EnvDigest as ProcessEnvDigest,
    EssPresence as ProcessPresence, EssTimestamp as ProcessTimestamp,
    ListeningSocket as ProcessListeningSocket, LogStream as ProcessLogStream,
    LogStreamSelection as ProcessLogStreamSelection, ProcessCpu, ProcessDeadline, ProcessExit,
    ProcessKind, ProcessLease, ProcessLeaseRequest, ProcessLeaseState, ProcessListening,
    ProcessLogLine, ProcessLogTail, ProcessMemory, ProcessOwner, ProcessPage, ProcessRecord,
    ProcessStartInput, ProcessStartInputEnv as ProcessEnv, ProcessState, ProcessStopByOwnerInput,
    ProcessStopByOwnerResult, ProcessStopped, ProcessStreamEnd, ProcessStreamGap,
    ProcessStreamItem, ProcessStreamItemKind, ProcessTransition,
    SocketProtocol as ProcessSocketProtocol,
};

impl From<DateTime<Utc>> for ProcessTimestamp {
    /// The same instant, to the nanosecond, so a chrono-held record time reaches the wire unchanged.
    fn from(value: DateTime<Utc>) -> Self {
        let nanos = i128::from(value.timestamp()) * 1_000_000_000
            + i128::from(value.timestamp_subsec_nanos());
        Self(
            time::OffsetDateTime::from_unix_timestamp_nanos(nanos)
                .expect("every chrono UTC instant lies in time's range"),
        )
    }
}

/// Gives one closed vocabulary the `Copy`, `Eq` and `Hash` a closed vocabulary has and its wire
/// spelling. ESS 0.69 names each generated variant after its spelling, so the variants are the
/// names the code uses; the macro lists every variant so a new spelling fails to compile here.
macro_rules! process_vocabulary {
    ($type:ty { $($variant:ident => $spelling:literal),+ $(,)? }) => {
        impl Copy for $type {}
        impl Eq for $type {}
        impl std::hash::Hash for $type {
            fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                self.as_str().hash(state);
            }
        }
        impl $type {
            /// The wire spelling, which is also the store column spelling.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $spelling,)+
                }
            }
        }
    };
}

process_vocabulary!(ProcessState {
    Ended => "ended",
    Running => "running",
    Starting => "starting",
    Stopping => "stopping",
});
process_vocabulary!(ProcessEndedBy {
    // The main process exited.
    Exit => "exit",
    // The `expires_at` deadline was reached (S11).
    ExpiresAt => "expires-at",
    // The lease expired (S4).
    LeaseExpiry => "lease-expiry",
    // An explicit stop, of one record or by owner (S5).
    Stop => "stop",
    // The `timeout_ms` deadline was reached (S11).
    Timeout => "timeout",
    // The record's cgroup was gone when the daemon reconciled it (S3).
    Vanished => "vanished",
});
process_vocabulary!(ProcessDeadlineSource {
    ExpiresAt => "expires-at",
    Timeout => "timeout",
});
process_vocabulary!(ProcessLeaseState {
    Active => "active",
    Expired => "expired",
    Expiring => "expiring",
});
process_vocabulary!(ProcessLogStream {
    Stderr => "stderr",
    Stdout => "stdout",
});
process_vocabulary!(ProcessLogStreamSelection {
    Both => "both",
    Stderr => "stderr",
    Stdout => "stdout",
});
process_vocabulary!(ProcessSocketProtocol {
    Tcp => "tcp",
    Udp => "udp",
});
process_vocabulary!(ProcessProfile {
    // The one profile this family admits, requested explicitly and never defaulted (S2).
    Host => "host",
});
process_vocabulary!(ProcessConfinement {
    // What every host-process record reports (S2).
    None => "none",
});
process_vocabulary!(ProcessKind {
    Process => "process",
});
process_vocabulary!(ProcessStreamItemKind {
    // The terminal item, after which the stream closes (S12).
    Ended => "ended",
    // One `process.*` event from the event log.
    Event => "event",
    // Log bytes the S7 bound discarded before the reader reached them.
    Gap => "gap",
    // One output line from the S7 log.
    Line => "line",
});

impl<T> ProcessPresence<T> {
    /// The value, when present.
    pub fn as_option(&self) -> Option<&T> {
        match self {
            Self::Present(value) => Some(value),
            Self::Absent => None,
        }
    }
}

impl<T> From<Option<T>> for ProcessPresence<T> {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Absent, Self::Present)
    }
}

/// The capability fact a daemon publishes only when its delegated cgroup v2 subtree is usable for
/// process cgroups, on the personal Unix socket of a daemon whose uid is the caller's (ADR 0036
/// S2). Absent, every `process.start` is `process.host-unserved` and nothing runs.
pub const PROCESS_HOST_FACT: &str = "process.host";

/// The prefix of every host-process record id: `proc_` and the minted identifier, ASCII
/// alphanumerics only, as `ws_`, `ex_` and `ses_` are for theirs (bundle `0.20.0`, `process-id`).
pub const PROCESS_ID_PREFIX: &str = "proc_";

/// Most `argv` items a start admits (S1); beyond it, `process.argv-invalid`.
pub const MAX_PROCESS_ARGV_ITEMS: usize = 256;
/// Most bytes of all `argv` items together (S1); beyond it, `process.argv-invalid`.
pub const MAX_PROCESS_ARGV_BYTES: usize = 131_072;
/// Most bytes of a start's `cwd` (S1), the `maxLength` the process record's `cwd` publishes from
/// bundle `0.28.0`; beyond it, `process.cwd-invalid`, decided before any file-system call.
pub const MAX_PROCESS_CWD_BYTES: usize = 4_096;
/// Most `env` entries a start admits (S1); beyond it, `process.env-invalid`.
pub const MAX_PROCESS_ENV_ITEMS: usize = 256;
/// Most bytes of all `env` names and values together (S1); beyond it, `process.env-invalid`.
pub const MAX_PROCESS_ENV_BYTES: usize = 131_072;
/// Most bytes of the owner `session` and of the owner `name`, each (S1); beyond it, or empty,
/// `process.owner-invalid`.
pub const MAX_PROCESS_OWNER_BYTES: usize = 256;
/// Most bytes of `reason`, and of a keep's `keep_reason` (S1, S4); an empty or longer `reason` is
/// `process.reason-required`, a keep without a `keep_reason` `process.keep-reason-required`.
pub const MAX_PROCESS_REASON_BYTES: usize = 4_096;
/// Largest `timeout_ms`, and how far ahead `expires_at` may lie (S11); zero or beyond it is
/// `process.timeout-invalid`, an `expires_at` beyond it or nearer than [`MIN_LEASE_TTL_MS`]
/// `process.expires-at-invalid`.
pub const MAX_PROCESS_TIMEOUT_MS: u64 = MAX_LEASE_TTL_MS;
/// Most non-terminal records one subject holds; a start beyond it is `process.limit-exceeded`.
pub const MAX_PROCESSES_PER_SUBJECT: u64 = 64;
/// Largest page `GET /v1/processes` returns, and its default `limit` (S6).
pub const MAX_PROCESS_LIST_ITEMS: u32 = 256;
/// The byte bound of one record's retained log (S7, spec point 14): beyond it the oldest bytes are
/// discarded, and the log states how many.
pub const MAX_PROCESS_LOG_BYTES: u64 = 8 * 1024 * 1024;
/// The longest log line kept whole; a longer one is kept cut at this bound, `truncated`, with its
/// full length, and never split into two lines (S7).
pub const MAX_PROCESS_LOG_LINE_BYTES: usize = 16 * 1024;
/// Largest tail, in bytes, `GET /v1/processes/{process_id}/logs` returns, and its default
/// `max_bytes` (S7).
pub const MAX_PROCESS_LOG_TAIL_BYTES: u64 = 1_048_576;
/// How long an ended record, and its log, is retained (S7).
pub const PROCESS_RETAIN_ENDED_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
/// How many ended records, and their logs, one subject retains (S7).
pub const PROCESS_RETAIN_ENDED_COUNT: u64 = 256;
/// The grace between `SIGTERM` to every cgroup member and `cgroup.kill` on every stop (S3).
pub const PROCESS_STOP_GRACE_MS: u64 = 10_000;

// The workload family of ADR 0056 (bundles `0.33.0` to `0.35.0`).

/// The capability fact of ADR 0056 decision 1: the exec confinement facts were proved and a
/// throwaway image-view run succeeded.
pub const WORKLOAD_SUPERVISED_FACT: &str = "workload.supervised";
/// What every workload id begins with; ASCII letters and digits follow (ADR 0056 decision 9).
pub const WORKLOAD_ID_PREFIX: &str = "wl_";
/// The most characters of a workload id.
pub const MAX_WORKLOAD_ID_CHARS: usize = 32;
/// The grace between the stop signal to the run's cgroup and `cgroup.kill` when the spec names
/// none: the host process grace, [`PROCESS_STOP_GRACE_MS`] (ADR 0056 decision 5).
pub const WORKLOAD_STOP_GRACE_MS: u64 = PROCESS_STOP_GRACE_MS;
/// The longest grace a workload spec may name for its stop, in milliseconds (ADR 0059 decision
/// 6, bundle `0.35.0`).
pub const MAX_WORKLOAD_STOP_GRACE_MS: u64 = 300_000;
/// The first back-off of ADR 0056 decision 5 (W4).
pub const WORKLOAD_BACKOFF_BASE_MS: u64 = 1_000;
/// The longest back-off of ADR 0056 decision 5 (W4).
pub const WORKLOAD_BACKOFF_MAX_MS: u64 = 60_000;
/// A run at least this long resets the back-off to its first step (ADR 0056 decision 5, bundle
/// `0.34.0`).
pub const WORKLOAD_STABLE_MS: u64 = 30_000;
/// The consecutive ends of a restart policy after which the workload is `failed` and no run
/// follows (ADR 0056 decision 5, bundle `0.34.0`); a start resets the count.
pub const MAX_WORKLOAD_CONSECUTIVE_RESTARTS: u32 = 100;
/// The bytes of one workload's log ring, every run's stdout and stderr (ADR 0056 decision 9).
pub const MAX_WORKLOAD_LOG_BYTES: u64 = 8 * 1024 * 1024;
/// The longest line the ring keeps whole; a longer one is kept cut, `truncated`.
pub const MAX_WORKLOAD_LOG_LINE_BYTES: usize = 16 * 1024;
/// The most text one `GET /v1/workloads/{id}/logs` answers.
pub const MAX_WORKLOAD_LOG_READ_BYTES: u64 = 1024 * 1024;
/// The most workloads one subject holds (ADR 0056 decision 10 step 3).
pub const MAX_WORKLOADS_PER_SUBJECT: u64 = 32;
/// The most workloads one deployment holds (ADR 0056 decision 10 step 3).
pub const MAX_WORKLOADS_PER_DEPLOYMENT: u64 = 128;
/// The fact `workload.supervised` is absent: no workload is deployed (decision 10 step 2).
pub const WORKLOAD_UNSERVED: &str = "workload.unserved";
/// The subject or the deployment holds the most workloads (decision 10 step 3).
pub const WORKLOAD_LIMIT: &str = "workload.limit";
/// `cpu_millicores` above the operator's exec CPU ceiling (decision 10 step 4).
pub const WORKLOAD_CPU_OVER_CEILING: &str = "workload.cpu-over-ceiling";
/// A workload of the subject has the name (decision 10 step 5).
pub const WORKLOAD_NAME_TAKEN: &str = "workload.name-taken";
/// No workload of the id is a record of the subject.
pub const WORKLOAD_NOT_FOUND: &str = "workload.not-found";
/// A delete of a workload that is not at rest, or whose cgroup exists.
pub const WORKLOAD_NOT_STOPPED: &str = "workload.not-stopped";
/// The longest `text` of one line item of the per-process stream (S12). A longer line is
/// delivered cut at this bound, at a character boundary, with `truncated: true` and its full
/// length, and never split into two items. Its own constant, at the S7 line bound's value.
pub const MAX_PROCESS_EVENT_LINE_BYTES: usize = 16 * 1024;
/// Most concurrent streams of one process (S12); the next is `process.events-readers-exceeded`.
pub const MAX_PROCESS_EVENT_READERS: usize = 8;
/// Most concurrent process event streams one subject holds, over all its records, live and ended
/// (S12); the next is `process.events-readers-exceeded`. It is the readers bound of every live
/// record the subject may hold: [`MAX_PROCESSES_PER_SUBJECT`] × [`MAX_PROCESS_EVENT_READERS`].
pub const MAX_PROCESS_EVENT_STREAMS_PER_SUBJECT: usize = 512;
/// Most concurrent process event streams one deployment holds, over every subject (S12); the next
/// is `process.events-readers-exceeded`. Only the daemon's own uid is served a host process, so it
/// is the subject bound.
pub const MAX_PROCESS_EVENT_STREAMS_PER_DEPLOYMENT: usize = 512;
/// The longest per-process stream cursor, in characters (S12).
pub const MAX_PROCESS_EVENT_CURSOR_CHARS: usize = 512;
/// The seven closed `process.*` variants of the one event union (S12), in ADR 0036's order. Each
/// carries `resource_kind: process`, the process id as `resource`, an operation cause and a
/// [`ProcessTransition`] observation. Output lines are never events in that log.
pub const PROCESS_EVENT_TRANSITIONS: [&str; 7] = [
    "process.started",
    "process.lease-renewed",
    "process.lease-expired",
    "process.timed-out",
    "process.stopped",
    "process.exited",
    "process.vanished",
];

/// `process.start` with no delegated cgroup v2 subtree usable for process cgroups (S2).
pub const PROCESS_HOST_UNSERVED: &str = "process.host-unserved";
/// A host-process request over the static-bearer TCP listener, the hosted Identity admission
/// profile or a network session authority (S2).
pub const PROCESS_HOST_POSTURE_REFUSED: &str = "process.host-posture-refused";
/// A host-process request from a peer whose uid is not the daemon's effective uid (S2).
pub const PROCESS_HOST_SUBJECT_MISMATCH: &str = "process.host-subject-mismatch";
/// A start with no `profile` (S2): the host profile is requested, never defaulted.
pub const PROCESS_PROFILE_REQUIRED: &str = "process.profile-required";
/// A start whose `profile` is not `host` (S2).
pub const PROCESS_PROFILE_UNKNOWN: &str = "process.profile-unknown";
/// An absent or empty `argv`, a NUL, or one beyond its bounds (S1).
pub const PROCESS_ARGV_INVALID: &str = "process.argv-invalid";
/// A `cwd` that is not an absolute canonical path to an existing directory reached without a
/// symlink (S1).
pub const PROCESS_CWD_INVALID: &str = "process.cwd-invalid";
/// An absent `env`, an invalid name, a NUL, or one beyond its bounds (S1).
pub const PROCESS_ENV_INVALID: &str = "process.env-invalid";
/// An absent owner, or an owner `session` or `name` that is empty or beyond its bound (S1).
pub const PROCESS_OWNER_INVALID: &str = "process.owner-invalid";
/// An absent or empty `reason`, or one beyond its bound (S1).
pub const PROCESS_REASON_REQUIRED: &str = "process.reason-required";
/// A non-terminal record of the subject with the same owner session already has this name (S1).
pub const PROCESS_NAME_CONFLICT: &str = "process.name-conflict";
/// An absent lease, neither or both of a TTL and `keep`, or a TTL outside
/// [`MIN_LEASE_TTL_MS`]..=[`MAX_LEASE_TTL_MS`] (S4).
pub const PROCESS_LEASE_INVALID: &str = "process.lease-invalid";
/// A `keep` lease without its own `keep_reason` (S4).
pub const PROCESS_KEEP_REASON_REQUIRED: &str = "process.keep-reason-required";
/// The subject already holds [`MAX_PROCESSES_PER_SUBJECT`] non-terminal records.
pub const PROCESS_LIMIT_EXCEEDED: &str = "process.limit-exceeded";
/// No record of the subject has this id; another subject's record answers exactly the same.
pub const PROCESS_NOT_FOUND: &str = "process.not-found";
/// A `timeout_ms` of zero or beyond [`MAX_PROCESS_TIMEOUT_MS`] (S11).
pub const PROCESS_TIMEOUT_INVALID: &str = "process.timeout-invalid";
/// An `expires_at` that is not an RFC 3339 UTC instant, is nearer than [`MIN_LEASE_TTL_MS`] or
/// lies beyond [`MAX_PROCESS_TIMEOUT_MS`] (S11).
pub const PROCESS_EXPIRES_AT_INVALID: &str = "process.expires-at-invalid";
/// A stream of a process that already has [`MAX_PROCESS_EVENT_READERS`] concurrent readers, of a
/// subject that holds [`MAX_PROCESS_EVENT_STREAMS_PER_SUBJECT`] or of a deployment that holds
/// [`MAX_PROCESS_EVENT_STREAMS_PER_DEPLOYMENT`] (S12).
pub const PROCESS_EVENTS_READERS_EXCEEDED: &str = "process.events-readers-exceeded";

/// One named refusal of the host-process family: its code, HTTP status, class and message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessRefusal {
    pub code: &'static str,
    pub status: u16,
    pub class: ErrorClass,
    pub message: &'static str,
}

const fn process_refusal_entry(
    code: &'static str,
    status: u16,
    message: &'static str,
) -> ProcessRefusal {
    let class = match status {
        501 => ErrorClass::Unserved,
        409 => ErrorClass::Conflict,
        429 => ErrorClass::Exhausted,
        _ => ErrorClass::Refused,
    };
    ProcessRefusal {
        code,
        status,
        class,
        message,
    }
}

/// ADR 0036 § Named refusals for the slices on this surface (S1-S7, S11, S12), in the ADR's order.
/// S8 (containers) and S9 (adoption) add theirs with their routes.
pub const PROCESS_REFUSALS: [ProcessRefusal; 18] = [
    process_refusal_entry(
        PROCESS_HOST_UNSERVED,
        501,
        "This daemon serves no host process: its delegated cgroup subtree is not usable for process cgroups.",
    ),
    process_refusal_entry(
        PROCESS_HOST_POSTURE_REFUSED,
        403,
        "Host processes are served only on the personal Unix socket.",
    ),
    process_refusal_entry(
        PROCESS_HOST_SUBJECT_MISMATCH,
        403,
        "Host processes are served only to a peer whose uid is the daemon's own.",
    ),
    process_refusal_entry(
        PROCESS_PROFILE_REQUIRED,
        422,
        "A host process requires the profile to be requested explicitly.",
    ),
    process_refusal_entry(
        PROCESS_PROFILE_UNKNOWN,
        422,
        "The only host-process profile is host.",
    ),
    process_refusal_entry(
        PROCESS_ARGV_INVALID,
        422,
        "argv must be a non-empty, bounded program and arguments without NUL bytes.",
    ),
    process_refusal_entry(
        PROCESS_CWD_INVALID,
        422,
        "cwd must be an absolute canonical path to an existing directory reached without a symlink.",
    ),
    process_refusal_entry(
        PROCESS_ENV_INVALID,
        422,
        "env must be a bounded map of valid names to values without NUL bytes.",
    ),
    process_refusal_entry(
        PROCESS_OWNER_INVALID,
        422,
        "The owner session and owner name are both required, non-empty and bounded.",
    ),
    process_refusal_entry(
        PROCESS_REASON_REQUIRED,
        422,
        "A host process requires a bounded reason.",
    ),
    process_refusal_entry(
        PROCESS_NAME_CONFLICT,
        409,
        "Another live host process of this owner session already carries this name.",
    ),
    process_refusal_entry(
        PROCESS_LEASE_INVALID,
        422,
        "The lease must be a TTL within the lease bounds or a keep.",
    ),
    process_refusal_entry(
        PROCESS_KEEP_REASON_REQUIRED,
        422,
        "A keep lease requires its own keep reason.",
    ),
    process_refusal_entry(
        PROCESS_LIMIT_EXCEEDED,
        429,
        "The subject holds the maximum number of live host processes.",
    ),
    process_refusal_entry(PROCESS_NOT_FOUND, 404, "Host process was not found."),
    process_refusal_entry(
        PROCESS_TIMEOUT_INVALID,
        422,
        "timeout_ms must be positive and within the process timeout bound.",
    ),
    process_refusal_entry(
        PROCESS_EXPIRES_AT_INVALID,
        422,
        "expires_at must be an RFC 3339 UTC instant at least the minimum lease TTL ahead and within the process timeout bound.",
    ),
    process_refusal_entry(
        PROCESS_EVENTS_READERS_EXCEEDED,
        429,
        "This host process, its subject or the deployment already holds the maximum number of concurrent event streams.",
    ),
];

/// Renewing a lease the daemon's lease clock has already expired, on every renewable resource: a
/// workspace, an exec and (S4) a host process.
pub const LEASE_EXPIRED: &str = "lease.expired";

/// The refusals the host-process inputs declare that are not the family's own: codes shared with
/// the other leased resources, with the status, class and message they already answer there.
/// `process.lease.renew` declares [`LEASE_EXPIRED`] beside its `process.*` refusals.
pub const PROCESS_SHARED_REFUSALS: [ProcessRefusal; 1] = [process_refusal_entry(
    LEASE_EXPIRED,
    409,
    "An expired lease cannot be renewed.",
)];

/// The named refusal of this surface with `code`, if it is one.
pub fn process_refusal(code: &str) -> Option<ProcessRefusal> {
    PROCESS_REFUSALS
        .iter()
        .copied()
        .find(|refusal| refusal.code == code)
}

/// The query of `GET /v1/processes` (S6). Hand-written: a query string arrives as text, and ESS
/// realizes an `Integer` as a JSON number, which a query-string decoder cannot read. Every filter
/// is optional; `limit` defaults to, and may not exceed, [`MAX_PROCESS_LIST_ITEMS`]; `cursor` is
/// the previous page's `next_cursor`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessListQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ProcessState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// The query of `GET /v1/processes/{process_id}/logs` (S7), hand-written for the reason
/// [`ProcessListQuery`] is. `stream` defaults to both; `max_bytes` defaults to, and may not exceed,
/// [`MAX_PROCESS_LOG_TAIL_BYTES`], and zero is refused as a query outside its schema.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessLogsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<ProcessLogStreamSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

impl ProcessLogsQuery {
    /// The stream selection, both when absent.
    pub fn selection(&self) -> ProcessLogStreamSelection {
        self.stream.unwrap_or(ProcessLogStreamSelection::Both)
    }

    /// The byte budget, [`MAX_PROCESS_LOG_TAIL_BYTES`] when absent.
    pub fn budget(&self) -> u64 {
        self.max_bytes.unwrap_or(MAX_PROCESS_LOG_TAIL_BYTES)
    }
}

/// The query of `GET /v1/processes/{process_id}/events` (S12), hand-written for the reason
/// [`ProcessListQuery`] is. `cursor` is the opaque cursor of the last item a reader received;
/// absent, the stream starts with what the event log and the log still hold.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessEventsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// The position one per-process stream item's cursor states (S12), as
/// `pe1.{process}.{source}.{generation}.{seq}.{offset}`: the record whose stream carried it, the
/// event-log source and generation, the event-log seq through which every event of the record was
/// delivered, and the log byte offset after the last delivered line. Clients treat the cursor as
/// opaque; this is the daemon's reading of it, held to the bundle's `process-event-cursor`
/// pattern by `cargo xtask check-bundle`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessEventCursor {
    pub process: String,
    pub source: String,
    pub generation: u64,
    pub seq: u64,
    pub offset: u64,
}

impl ProcessEventCursor {
    /// The position `text` states when it matches the published `process-event-cursor` pattern
    /// and is at most [`MAX_PROCESS_EVENT_CURSOR_CHARS`] long; `None` for anything else. The
    /// pattern bounds no number's width, so a number beyond `u64` reads as `u64::MAX`: a
    /// generation no source has, a seq beyond every barrier, an offset beyond every log.
    pub fn parse(text: &str) -> Option<Self> {
        fn tail_of<'a>(
            part: &'a str,
            prefix: &str,
            allowed: impl Fn(u8) -> bool,
        ) -> Option<&'a str> {
            let tail = part.strip_prefix(prefix)?;
            (!tail.is_empty() && tail.bytes().all(allowed)).then_some(part)
        }
        fn number(part: &str, zero: bool) -> Option<u64> {
            let canonical = !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && (part == "0" || !part.starts_with('0'));
            let value = canonical.then(|| part.parse().unwrap_or(u64::MAX))?;
            (zero || value > 0).then_some(value)
        }
        if text.chars().count() > MAX_PROCESS_EVENT_CURSOR_CHARS {
            return None;
        }
        let mut parts = text.strip_prefix("pe1.")?.split('.');
        let process = tail_of(parts.next()?, "proc_", |byte| byte.is_ascii_alphanumeric())?;
        let source = tail_of(parts.next()?, "scope_", |byte| {
            byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
        })?;
        let generation = number(parts.next()?, false)?;
        let seq = number(parts.next()?, true)?;
        let offset = number(parts.next()?, true)?;
        parts.next().is_none().then(|| Self {
            process: process.to_owned(),
            source: source.to_owned(),
            generation,
            seq,
            offset,
        })
    }
}

impl std::fmt::Display for ProcessEventCursor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "pe1.{}.{}.{}.{}.{}",
            self.process, self.source, self.generation, self.seq, self.offset
        )
    }
}

/// Content-free accounting. Queued bytes are not a claim of client receipt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnrecordedOutput {
    pub stdout_observed_bytes: u64,
    pub stderr_observed_bytes: u64,
    pub stdout_queued_bytes: u64,
    pub stderr_queued_bytes: u64,
    pub queue_high_water_frames: u32,
}

/// Development raw-pipe start shape. The daemon route is implemented but not released; this closed
/// shape does not change immutable 0.1.0 or 0.2.0 bundle bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipeSessionStartInput {
    #[serde(default, skip_serializing_if = "CaptureMode::is_recorded")]
    pub capture: CaptureMode,
    pub exec: ExecStartInput,
    pub input_limit_bytes: u64,
    pub frame_limit_bytes: u64,
    pub queued_frames: u32,
    /// The channel this session carries. Omitted means [`SessionMode::Pipes`], and that default is
    /// what enforces design 05 section 2 mechanically: no existing client can be handed a terminal.
    #[serde(default)]
    pub mode: SessionMode,
    /// The initial terminal window, required for `pty` and refused for `pipes` (design 13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<PtyWindow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionKind {
    #[serde(rename = "session")]
    Session,
}

/// The channel a session carries, never the kind of resource it is (design 13).
///
/// `SessionKind` is the *resource* axis and holds one variant; growing it would make a terminal a
/// different kind of resource from a pipe session, which is the split ADR 0008 refused. This is the
/// channel axis, already carried as `mode` on the durable resource, and it is what grows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionMode {
    /// Three descriptors, separately attributed, and a machine protocol may run on them (ADR 0007).
    #[default]
    Pipes,
    /// One terminal: merged output, a line discipline, a window and a hangup (design 13).
    Pty,
}

/// A terminal window in cells. Pixel dimensions are not on the wire and are set to zero.
///
/// **Deserialization admits exactly what the published schema admits, and nothing decides the
/// answer but [`Self::within_bounds`].** The axes are declared
/// `{"type": "integer", "minimum": 1, "maximum": 1000}`, and JSON Schema 2020-12 defines `integer`
/// as *any number with a zero fractional part* — so `-1`, `1001`, `1e30` and `80.0` are all
/// well-typed members of the vocabulary, and the published answer to each is decided by the range
/// alone. A Rust integer field decided it instead, three times running: `u16` cut the vocabulary at
/// 65535, `u64` moved the cut to −1, and neither ever admitted `80.0` — which any client whose
/// window came out of a division writes, because `json.dumps({"columns": width / 2})` is `80.0`.
/// Refusing that as "outside the closed vocabulary" was a false statement about an admitted frame.
///
/// So the axis reads every JSON number with a zero fractional part. A value in bounds is carried
/// exactly; one out of bounds is saturated to a value that is also out of bounds, because past the
/// range the contract only cares *that* it is out. A number with a fractional part is refused,
/// which is true: it is outside the vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PtyWindow {
    pub columns: u64,
    pub rows: u64,
}

/// The two axes, read the way the published schema declares them.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct PtyWindowFields {
    columns: WindowAxis,
    rows: WindowAxis,
}

/// One JSON Schema `integer`, and where it sits relative to what a `u64` can hold.
///
/// `Below` and `Above` are not errors: the published schemas declare these fields `integer` with a
/// `minimum` and a `maximum`, so a value outside the range is an admitted member of the vocabulary
/// that the field's own bound refuses. Which refusal it earns is the field's business — see the
/// three readers below — and this only reports where the number fell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JsonInteger {
    Exact(u64),
    Below,
    Above,
}

/// Reads any JSON number with a zero fractional part, which is what JSON Schema 2020-12 means by
/// `"type": "integer"`.
///
/// **The one rule, in one place.** A Rust integer field deciding what a published `integer` admits
/// is the defect this wave has surfaced three times: `u16` cut the terminal window at 65535, `u64`
/// moved that cut to −1, and `sequence` and `grace_ms` — one property over, on every client frame
/// of *both* channel vocabularies — still refused `1.0`. Every reader that takes a client's integer
/// goes through here, so the only thing that decides the answer is the field's declared range.
///
/// One residual and it is named rather than hidden: a literal `serde_json` itself cannot parse —
/// `1e1000`, or several hundred digits — fails in the number parser before this is reached.
fn read_json_integer<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
    what: &'static str,
) -> Result<JsonInteger, D::Error> {
    let number = serde_json::Number::deserialize(deserializer)?;
    if let Some(value) = number.as_u64() {
        return Ok(JsonInteger::Exact(value));
    }
    if number.as_i64().is_some_and(|value| value < 0) {
        return Ok(JsonInteger::Below);
    }
    let Some(value) = number.as_f64() else {
        return Err(serde::de::Error::custom(format!("{what} is a JSON number")));
    };
    if value.is_nan() || value.fract() != 0.0 {
        return Err(serde::de::Error::custom(format!(
            "{what} is an integer: a number with a zero fractional part"
        )));
    }
    if value < 0.0 {
        return Ok(JsonInteger::Below);
    }
    if value >= 18_446_744_073_709_551_615.0 {
        return Ok(JsonInteger::Above);
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(JsonInteger::Exact(value as u64))
}

#[derive(Debug, Clone, Copy)]
struct WindowAxis(u64);

impl<'de> Deserialize<'de> for WindowAxis {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The declared range is 1..=1000, so `0` and `u64::MAX` are both outside it and
        // `within_bounds` refuses either. Out of range in either direction is out of range.
        Ok(Self(
            match read_json_integer(deserializer, "a terminal window axis")? {
                JsonInteger::Exact(value) => value,
                JsonInteger::Below => 0,
                JsonInteger::Above => u64::MAX,
            },
        ))
    }
}

/// A client frame's `sequence`, declared `integer` in `1..=18446744073709551615`.
///
/// Saturating below to `0` puts it outside the declared minimum, and the attachment answers
/// `session.sequence-invalid` — the published refusal for a sequence that is not the next one.
/// Saturating above to `u64::MAX` leaves it inside the declared range, which is right: that value
/// *is* the declared maximum, and it earns `session.sequence-invalid` for not being the next one.
fn read_frame_sequence<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    Ok(
        match read_json_integer(deserializer, "a client frame sequence")? {
            JsonInteger::Exact(value) => value,
            JsonInteger::Below => 0,
            JsonInteger::Above => u64::MAX,
        },
    )
}

/// A signal frame's `grace_ms`, declared `integer` in `0..=60000`.
///
/// Both saturations go **up**, unlike the window's. `0` is inside this field's declared range, so
/// mapping a negative there would turn a value outside the vocabulary's minimum into a valid
/// zero-grace signal; `u64::MAX` is above the declared maximum and earns `session.signal-invalid`,
/// which is the published answer for a grace outside the bound.
fn read_grace_ms<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    Ok(
        match read_json_integer(deserializer, "a signal grace in milliseconds")? {
            JsonInteger::Exact(value) => value,
            JsonInteger::Below | JsonInteger::Above => u64::MAX,
        },
    )
}

impl<'de> Deserialize<'de> for PtyWindow {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let fields = PtyWindowFields::deserialize(deserializer)?;
        Ok(Self {
            columns: fields.columns.0,
            rows: fields.rows.0,
        })
    }
}

impl PtyWindow {
    /// Whether both axes are within 1..=1000 cells.
    ///
    /// Zero is outside the bounds rather than a request for a default: a zero dimension is how a
    /// terminal says *I do not know*, which is not what a client that sent a window meant.
    #[must_use]
    pub const fn within_bounds(&self) -> bool {
        self.columns >= 1
            && self.columns <= MAX_PTY_WINDOW_COLUMNS as u64
            && self.rows >= 1
            && self.rows <= MAX_PTY_WINDOW_ROWS as u64
    }

    /// The window as the `TIOCSWINSZ` field pair, once it is known to be in bounds.
    ///
    /// The axes are `u64` on the wire and `unsigned short` at the kernel **on purpose**. Design 13
    /// discusses 65535 by name — "the kernel field is an `unsigned short`, so 65535 is deliverable"
    /// — so a client is invited to try it, and a `u16` field made 65536 fail `serde` decoding
    /// before `within_bounds` ran. That put the boundary between "your window is out of range" and
    /// "your frame is not a frame" at 65535, a number no released document names, inside a range
    /// the published schema describes with one rule and one refusal code. Now every integer
    /// `serde_json` will parse decodes — negative, fractional-zero or enormous — and the range is
    /// the only rule applied to it. The residual is `serde_json`'s own number parser, which refuses
    /// `1e1000` and a several-hundred-digit literal before any of this is reached; that boundary is
    /// the parser's, is the same for every numeric field on the wire, and is not one this type can
    /// move.
    #[must_use]
    pub const fn cells(&self) -> Option<(u16, u16)> {
        if !self.within_bounds() {
            return None;
        }
        #[allow(clippy::cast_possible_truncation)] // `within_bounds` bounds both axes by 1000.
        Some((self.columns as u16, self.rows as u16))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionState {
    Accepted,
    Ready,
    Attached,
    Exited,
    Cancelled,
    Expired,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionAttachmentState {
    Pending,
    Available,
    Attached,
    Consumed,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipeSessionLimits {
    pub input_bytes: u64,
    pub frame_bytes: u64,
    pub queued_frames: u32,
}

/// Durable raw-pipe session resource. Its lease is the projection of the single underlying exec
/// lease; it is evidence, not a second cleanup authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipeSession {
    #[serde(default, skip_serializing_if = "CaptureMode::is_recorded")]
    pub capture: CaptureMode,
    pub id: String,
    pub kind: SessionKind,
    pub mode: SessionMode,
    pub exec: String,
    pub workspace: String,
    pub state: SessionState,
    pub attachment: SessionAttachmentState,
    pub observed_at: DateTime<Utc>,
    pub capability_snapshot: String,
    pub limits: PipeSessionLimits,
    pub exit: Option<ExecExit>,
    pub lease: LeaseObservation,
}

/// Hosted request to mint one proof-bound attachment authority (ADR 0027).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionAuthorityMintInput {
    /// Raw 32-byte Ed25519 public key encoded as unpadded base64url.
    pub public_key: String,
}

/// One-time authority returned only by the hosted mint response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionAttachmentAuthority {
    pub authority_id: String,
    pub authority: String,
    pub expires_at: DateTime<Utc>,
}

/// Bytes an attachment client signs and the daemon verifies for ADR 0027.
///
/// Length-prefixing prevents any field boundary from being reinterpreted. The timestamp is signed
/// as its canonical decimal representation so implementations outside Rust can reproduce it.
#[must_use]
pub fn session_authority_transcript(
    authority_id: &str,
    exporter: &[u8; 32],
    timestamp_ms: i64,
) -> Vec<u8> {
    let timestamp = timestamp_ms.to_string();
    let mut transcript = Vec::with_capacity(
        SESSION_AUTHORITY_TRANSCRIPT_DOMAIN.len()
            + authority_id.len()
            + exporter.len()
            + timestamp.len()
            + 32,
    );
    for part in [
        SESSION_AUTHORITY_TRANSCRIPT_DOMAIN.as_bytes(),
        authority_id.as_bytes(),
        exporter.as_slice(),
        timestamp.as_bytes(),
    ] {
        transcript.extend_from_slice(&(part.len() as u64).to_be_bytes());
        transcript.extend_from_slice(part);
    }
    transcript
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionAbsence {
    pub kind: SessionKind,
    pub id: String,
    pub absent: bool,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipeSessionCapabilities {
    #[serde(default)]
    pub capture_modes: Vec<CaptureMode>,
    #[serde(default)]
    pub max_attachments: u32,
    #[serde(default)]
    pub send_timeout_ms: u64,
    #[serde(default)]
    pub attachment_lifetime_ms: u64,
    pub contract: String,
    pub transport: String,
    pub capability_snapshot: String,
    pub lease_required: bool,
    pub single_attachment: bool,
    pub network: AppliedNetwork,
    pub max_input_bytes: u64,
    pub max_frame_bytes: u64,
    pub max_queued_frames: u32,
    /// The modes this daemon serves, derived from the capability facts and never a second source
    /// of truth. `pty` appears only when `sessions.pty` was probe-verified (design 13).
    pub modes: Vec<SessionMode>,
    pub max_window_columns: u16,
    pub max_window_rows: u16,
    /// The control-frame rate an attachment is held to, and the window it is counted over.
    ///
    /// Every other bound a client must obey is on this document; these two were enforced and
    /// unpublished, which made the one bound a terminal client is most likely to cross the only one
    /// it could not read. `Ping` shares the budget, so a client choosing a keepalive interval needs
    /// both numbers to choose it safely.
    pub max_controls_per_window: u32,
    pub control_window_ms: u64,
}

/// Every integer a client may put on a session channel, read the way the published schemas declare
/// one — see [`read_json_integer`].
///
/// The enumeration is exhaustive over both channel-frame vocabularies. Client frames carry three
/// distinct integer fields: `sequence` (on all four kinds, both vocabularies), `grace_ms` (on
/// `signal`) and the terminal window's `columns`/`rows` (on `resize`). Every one of them goes
/// through the shared reader.
///
/// The remaining integers in those documents are on **server** frames — `output.sequence`,
/// `truncated.sequence`, `exit.sequence`, `protocol-error.sequence` and `exit.code` — and are left
/// as plain Rust integers on purpose: substrate constructs them and never reads a client's bytes
/// into one, so no Rust type there can mis-refuse anything a client sent. What the schema
/// constrains for those is what substrate emits, and it emits in-range values by construction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum PipeClientFrame {
    Stdin {
        #[serde(deserialize_with = "read_frame_sequence")]
        sequence: u64,
        content: Base64Content,
    },
    CloseInput {
        #[serde(deserialize_with = "read_frame_sequence")]
        sequence: u64,
    },
    Signal {
        #[serde(deserialize_with = "read_frame_sequence")]
        sequence: u64,
        signal: Signal,
        #[serde(deserialize_with = "read_grace_ms")]
        grace_ms: u64,
    },
    /// A new terminal window for a `pty` session (design 13). There is no `close-input` companion:
    /// a pty has no half-close, so a client ends input by sending the terminal's own EOF character
    /// as ordinary input bytes.
    Resize {
        #[serde(deserialize_with = "read_frame_sequence")]
        sequence: u64,
        window: PtyWindow,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum PipeServerFrame {
    Output {
        sequence: u64,
        stream: OutputStream,
        content: Base64Content,
    },
    Truncated {
        sequence: u64,
        stream: OutputStream,
    },
    Exit {
        sequence: u64,
        state: ExecState,
        exit: Option<ExecExit>,
    },
    /// The code is [`SessionProtocolErrorCode`] and not a `String`, so "a session attachment can
    /// only send a code the contract publishes" is a property of this type rather than of the one
    /// function that used to be the only door. A `String` here was the same convention the enum was
    /// introduced to replace.
    ProtocolError {
        sequence: u64,
        code: SessionProtocolErrorCode,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecOutputQuery {
    pub stream: OutputStream,
    pub offset: u64,
    pub limit_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputSlice {
    pub exec: String,
    pub stream: OutputStream,
    pub offset: u64,
    pub returned_bytes: u64,
    pub next_offset: u64,
    pub eof: bool,
    pub truncated: bool,
    pub content: Base64Content,
    pub observed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilitySnapshot {
    pub snapshot: String,
    pub driver: HostDriverKind,
    pub driver_version: String,
    pub config_generation: u64,
    pub probed_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<DateTime<Utc>>,
    pub facts: CapabilityFacts,
    /// Why a fact this deployment was configured to prove is absent from `facts` (design 37
    /// § 8): each distinct entry once, in the order [`withheld_facts`] writes, at most
    /// [`MAX_WITHHELD_FACTS`]. Absent when empty, so a snapshot without one keeps its bytes. An
    /// entry carries no host path and no file-system type.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub withheld: Vec<WithheldFact>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostDriverKind {
    #[serde(rename = "host")]
    Host,
    /// One claimed Kubernetes namespace: workspaces on PVCs, execs as Pods (ADR 0047 N7).
    /// Provenance only: a client chooses by facts, never by this word (invariant 4).
    #[serde(rename = "kubernetes")]
    Kubernetes,
}

impl HostDriverKind {
    /// Every variant, in declaration order: exactly the words the bundle's `driver` enum
    /// publishes from `0.25.0` on.
    pub const ALL: [Self; 2] = [Self::Host, Self::Kubernetes];
}

/// The fact a driver publishes once a connection from inside a run was observed to fail (ADR 0047
/// N5). Mechanism-neutral, beside the Linux `exec.no-egress`, whose meaning it does not change.
pub const CONFINEMENT_NO_EGRESS_FACT: &str = "confinement.no-egress";
/// An exec start with an inline capsule on a driver without the `exec.inline-capsule` fact
/// (ADR 0047 decision 12).
pub const EXEC_INLINE_CAPSULE_UNSERVED: &str = "exec.inline-capsule-unserved";
/// A signal outside the driver's published `exec.signals` (design 34 § 14 Q3 A).
pub const EXEC_SIGNAL_UNSERVED: &str = "exec.signal-unserved";
/// `workspace.adopt` on a driver that adopts no operator directory (design 34 § 14 Q3 A).
pub const WORKSPACE_ADOPT_UNSERVED: &str = "workspace.adopt-unserved";

/// One refusal a driver answers for a request member or a route it does not serve: always
/// [`UnservedRefusal::STATUS`] and [`UnservedRefusal::CLASS`], never retriable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnservedRefusal {
    /// The operation that raises it.
    pub operation: &'static str,
    pub code: &'static str,
    /// The request member it names, or `None` when the whole route is unserved.
    pub address: Option<&'static str>,
    pub message: &'static str,
}

impl UnservedRefusal {
    pub const STATUS: u16 = 501;
    pub const CLASS: &'static str = "unserved";
}

/// ADR 0047 decision 12's new code and design 34 § 14 Q3 A's two, as bundle `0.25.0` publishes
/// them. The one place the set is written down: the bundle check holds each vector to its row.
pub const DRIVER_UNSERVED_REFUSALS: [UnservedRefusal; 3] = [
    UnservedRefusal {
        operation: "exec.start",
        code: EXEC_INLINE_CAPSULE_UNSERVED,
        address: Some("capsule"),
        message: "An inline execution capsule is not served by this driver.",
    },
    UnservedRefusal {
        operation: "exec.signal",
        code: EXEC_SIGNAL_UNSERVED,
        address: Some("signal"),
        message: "The requested signal is not one this driver delivers.",
    },
    UnservedRefusal {
        operation: "workspace.adopt",
        code: WORKSPACE_ADOPT_UNSERVED,
        address: None,
        message: "This driver adopts no operator directory as a workspace.",
    },
];

/// `confinement.family.process-run`: the adapter serves running a program (design 30 § 4.3).
pub const CONFINEMENT_FAMILY_PROCESS_RUN_FACT: &str = "confinement.family.process-run";
/// `confinement.family.process-watch`: the adapter serves watching a running program.
pub const CONFINEMENT_FAMILY_PROCESS_WATCH_FACT: &str = "confinement.family.process-watch";
/// `confinement.family.output-read`: the adapter serves reading a run's output.
pub const CONFINEMENT_FAMILY_OUTPUT_READ_FACT: &str = "confinement.family.output-read";
/// `confinement.family.wait`: the adapter serves waiting for a run to end.
pub const CONFINEMENT_FAMILY_WAIT_FACT: &str = "confinement.family.wait";
/// `confinement.family.workspace`: the adapter serves a writable workspace.
pub const CONFINEMENT_FAMILY_WORKSPACE_FACT: &str = "confinement.family.workspace";
/// `confinement.family.filesystem-view`: the adapter serves a declared filesystem view.
pub const CONFINEMENT_FAMILY_FILESYSTEM_VIEW_FACT: &str = "confinement.family.filesystem-view";
/// `confinement.family.network-egress`: published only where the operator declared an aperture.
pub const CONFINEMENT_FAMILY_NETWORK_EGRESS_FACT: &str = "confinement.family.network-egress";
/// `confinement.family.network-ingress`: never published until ADR 0044 decision 5's reserved
/// fields are filled.
pub const CONFINEMENT_FAMILY_NETWORK_INGRESS_FACT: &str = "confinement.family.network-ingress";
/// `confinement.family.limits`: the adapter serves resource limits.
pub const CONFINEMENT_FAMILY_LIMITS_FACT: &str = "confinement.family.limits";
/// `confinement.family.audit`: the adapter serves the audit record.
pub const CONFINEMENT_FAMILY_AUDIT_FACT: &str = "confinement.family.audit";
/// `confinement.paths-are-host-paths`: a path the program sees is the host path.
pub const CONFINEMENT_PATHS_ARE_HOST_PATHS_FACT: &str = "confinement.paths-are-host-paths";
/// `confinement.whole-tree-kill`: a kill reaches every process of the tree.
pub const CONFINEMENT_WHOLE_TREE_KILL_FACT: &str = "confinement.whole-tree-kill";
/// `confinement.ipc-socket-allowlist`: socket families are an allowlist (ADR 0039).
pub const CONFINEMENT_IPC_SOCKET_ALLOWLIST_FACT: &str = "confinement.ipc-socket-allowlist";
/// `confinement.ipc-signals-contained`: no signal reaches a process outside the tree.
pub const CONFINEMENT_IPC_SIGNALS_CONTAINED_FACT: &str = "confinement.ipc-signals-contained";
/// `confinement.sealed-paths`: paths inside a writable workspace that stay unwritable.
pub const CONFINEMENT_SEALED_PATHS_FACT: &str = "confinement.sealed-paths";
/// `confinement.exec-subpaths`: exec admitted by declared subpath, not only by literal program.
pub const CONFINEMENT_EXEC_SUBPATHS_FACT: &str = "confinement.exec-subpaths";
/// `confinement.exec-denied-paths`: what a deny-list names does not execute (design 37 § 5).
pub const CONFINEMENT_EXEC_DENIED_PATHS_FACT: &str = "confinement.exec-denied-paths";
/// `confinement.private-tmpdir`: a per-run temporary directory no other run sees.
pub const CONFINEMENT_PRIVATE_TMPDIR_FACT: &str = "confinement.private-tmpdir";

/// A confinement contract family (ADR 0044 decision 1), as the wire names it: kebab-case, without
/// the `confinement.family.` prefix its fact carries (design 30 § 4.3 and § 4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfinementFamily {
    ProcessRun,
    ProcessWatch,
    OutputRead,
    Wait,
    Workspace,
    FilesystemView,
    NetworkEgress,
    NetworkIngress,
    Limits,
    Audit,
}

impl ConfinementFamily {
    /// Every family in ADR 0044 decision 1's order: the order the daemon refuses in, and exactly
    /// the enum bundle `0.26.0` publishes for `sandbox.requires.families`.
    pub const ALL: [Self; 10] = [
        Self::ProcessRun,
        Self::ProcessWatch,
        Self::OutputRead,
        Self::Wait,
        Self::Workspace,
        Self::FilesystemView,
        Self::NetworkEgress,
        Self::NetworkIngress,
        Self::Limits,
        Self::Audit,
    ];

    /// The wire word, as a start names it in `sandbox.requires.families`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ProcessRun => "process-run",
            Self::ProcessWatch => "process-watch",
            Self::OutputRead => "output-read",
            Self::Wait => "wait",
            Self::Workspace => "workspace",
            Self::FilesystemView => "filesystem-view",
            Self::NetworkEgress => "network-egress",
            Self::NetworkIngress => "network-ingress",
            Self::Limits => "limits",
            Self::Audit => "audit",
        }
    }

    /// The capability fact that states the family is served.
    #[must_use]
    pub const fn fact(self) -> &'static str {
        match self {
            Self::ProcessRun => CONFINEMENT_FAMILY_PROCESS_RUN_FACT,
            Self::ProcessWatch => CONFINEMENT_FAMILY_PROCESS_WATCH_FACT,
            Self::OutputRead => CONFINEMENT_FAMILY_OUTPUT_READ_FACT,
            Self::Wait => CONFINEMENT_FAMILY_WAIT_FACT,
            Self::Workspace => CONFINEMENT_FAMILY_WORKSPACE_FACT,
            Self::FilesystemView => CONFINEMENT_FAMILY_FILESYSTEM_VIEW_FACT,
            Self::NetworkEgress => CONFINEMENT_FAMILY_NETWORK_EGRESS_FACT,
            Self::NetworkIngress => CONFINEMENT_FAMILY_NETWORK_INGRESS_FACT,
            Self::Limits => CONFINEMENT_FAMILY_LIMITS_FACT,
            Self::Audit => CONFINEMENT_FAMILY_AUDIT_FACT,
        }
    }
}

/// A mechanism-neutral confinement property (design 30 § 4.3): the members of the `Fact` type of
/// `spec/confinement/` that reach the exec route, as the wire names them, without the
/// `confinement.` prefix their facts carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfinementProperty {
    PathsAreHostPaths,
    WholeTreeKill,
    IpcSocketAllowlist,
    IpcSignalsContained,
    SealedPaths,
    ExecSubpaths,
    ExecDeniedPaths,
    PrivateTmpdir,
}

impl ConfinementProperty {
    /// Every property in the `Fact` order of `spec/confinement/confinement.yaml`: the order the
    /// daemon refuses in, and the enum bundle `0.26.0` publishes for `sandbox.requires.facts`,
    /// with `exec-denied-paths` after `exec-subpaths` (design 37 § 5), which bundles `0.26.0` to
    /// `0.28.0` do not name.
    pub const ALL: [Self; 8] = [
        Self::PathsAreHostPaths,
        Self::WholeTreeKill,
        Self::IpcSocketAllowlist,
        Self::IpcSignalsContained,
        Self::SealedPaths,
        Self::ExecSubpaths,
        Self::ExecDeniedPaths,
        Self::PrivateTmpdir,
    ];

    /// The wire word, as a start names it in `sandbox.requires.facts`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::PathsAreHostPaths => "paths-are-host-paths",
            Self::WholeTreeKill => "whole-tree-kill",
            Self::IpcSocketAllowlist => "ipc-socket-allowlist",
            Self::IpcSignalsContained => "ipc-signals-contained",
            Self::SealedPaths => "sealed-paths",
            Self::ExecSubpaths => "exec-subpaths",
            Self::ExecDeniedPaths => "exec-denied-paths",
            Self::PrivateTmpdir => "private-tmpdir",
        }
    }

    /// The capability fact that states the property is proved.
    #[must_use]
    pub const fn fact(self) -> &'static str {
        match self {
            Self::PathsAreHostPaths => CONFINEMENT_PATHS_ARE_HOST_PATHS_FACT,
            Self::WholeTreeKill => CONFINEMENT_WHOLE_TREE_KILL_FACT,
            Self::IpcSocketAllowlist => CONFINEMENT_IPC_SOCKET_ALLOWLIST_FACT,
            Self::IpcSignalsContained => CONFINEMENT_IPC_SIGNALS_CONTAINED_FACT,
            Self::SealedPaths => CONFINEMENT_SEALED_PATHS_FACT,
            Self::ExecSubpaths => CONFINEMENT_EXEC_SUBPATHS_FACT,
            Self::ExecDeniedPaths => CONFINEMENT_EXEC_DENIED_PATHS_FACT,
            Self::PrivateTmpdir => CONFINEMENT_PRIVATE_TMPDIR_FACT,
        }
    }
}

/// `sandbox.requires` on an exec or session start (design 30 § 4.4): a closed object naming the
/// families and properties the start needs. An unknown name or member is not read at all; an
/// empty requirement or a duplicate is refused by [`validate_confinement_requires`]. Both answer
/// `request.schema-invalid` (422).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfinementRequires {
    #[serde(
        default,
        deserialize_with = "present_list",
        skip_serializing_if = "Option::is_none"
    )]
    pub families: Option<Vec<ConfinementFamily>>,
    #[serde(
        default,
        deserialize_with = "present_list",
        skip_serializing_if = "Option::is_none"
    )]
    pub facts: Option<Vec<ConfinementProperty>>,
}

/// Decodes an optional list that is present (a `requires` list, `exec_subpaths`): the schema
/// states `type: array`, so `null` is refused rather than read as an absent list; an absent
/// member stays `None`.
fn present_list<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<Vec<T>>, D::Error> {
    Vec::<T>::deserialize(deserializer).map(Some)
}

/// Checks the lexical rules of `sandbox.requires` the closed enums cannot state: it names at
/// least one family or property, no list it carries is empty, and no name appears twice. Each list
/// is therefore bounded by its enum's size.
///
/// # Errors
///
/// [`WireValidationError::ConfinementRequiresEmpty`] for `{}` or an empty list, and
/// [`WireValidationError::ConfinementRequiresDuplicate`] for a name listed twice. The daemon
/// answers both `request.schema-invalid` (422).
pub fn validate_confinement_requires(
    requires: &ConfinementRequires,
) -> Result<(), WireValidationError> {
    let lists = [
        requires.families.as_ref().map(Vec::len),
        requires.facts.as_ref().map(Vec::len),
    ];
    if lists.iter().all(Option::is_none) || lists.contains(&Some(0)) {
        return Err(WireValidationError::ConfinementRequiresEmpty);
    }
    let families = requires.families.as_deref().unwrap_or_default();
    let facts = requires.facts.as_deref().unwrap_or_default();
    if families.iter().collect::<BTreeSet<_>>().len() != families.len()
        || facts.iter().collect::<BTreeSet<_>>().len() != facts.len()
    {
        return Err(WireValidationError::ConfinementRequiresDuplicate);
    }
    Ok(())
}

/// A start's `requires.families` names a family the admitted snapshot does not serve (design 30
/// § 7, ADR 0044's code).
pub const CONFINEMENT_FAMILY_UNSERVED: &str = "confinement.family-unserved";
/// A start's `requires.facts` names a property the admitted snapshot does not prove (design 30
/// § 7, ADR 0044's code).
pub const CONFINEMENT_FACT_UNSERVED: &str = "confinement.fact-unserved";

/// Design 30 § 7's two refusals, as bundle `0.26.0` publishes them. `{name}` in the message is the
/// wire word of the first unmet requirement. A session start embeds the exec start's `sandbox`, so
/// it answers the same rows. The one place the set is written down: the bundle check holds each
/// vector to its row and to [`confinement_requires_refusal`].
pub const CONFINEMENT_UNSERVED_REFUSALS: [UnservedRefusal; 2] = [
    UnservedRefusal {
        operation: "exec.start",
        code: CONFINEMENT_FAMILY_UNSERVED,
        address: Some("sandbox.requires.families"),
        message: "Confinement family {name} is not served by this driver.",
    },
    UnservedRefusal {
        operation: "exec.start",
        code: CONFINEMENT_FACT_UNSERVED,
        address: Some("sandbox.requires.facts"),
        message: "Confinement fact {name} is not proved by this driver.",
    },
];

/// The refusal a start's `requires` earns against the facts of the snapshot it names, with its
/// rendered message, or `None` when every requirement holds (design 30 § 4.4). Families come
/// first, the first unserved one in [`ConfinementFamily::ALL`]'s order whatever order the start
/// wrote them in; then the first unproved property in [`ConfinementProperty::ALL`]'s order.
#[must_use]
pub fn confinement_requires_refusal(
    requires: &ConfinementRequires,
    facts: &CapabilityFacts,
) -> Option<(UnservedRefusal, String)> {
    let [family_row, fact_row] = CONFINEMENT_UNSERVED_REFUSALS;
    let families = requires.families.as_deref().unwrap_or_default();
    if let Some(family) = ConfinementFamily::ALL
        .into_iter()
        .find(|family| families.contains(family) && !facts.serves_family(*family))
    {
        return Some((
            family_row,
            family_row.message.replace("{name}", family.name()),
        ));
    }
    let properties = requires.facts.as_deref().unwrap_or_default();
    ConfinementProperty::ALL
        .into_iter()
        .find(|property| properties.contains(property) && !facts.proves(*property))
        .map(|property| {
            (
                fact_row,
                fact_row.message.replace("{name}", property.name()),
            )
        })
}

/// The most entries `sandbox.exec_subpaths` holds (design 37 § 2).
pub const MAX_EXEC_SUBPATHS: usize = 64;
/// The most entries `sandbox.exec_denied_paths` holds (design 37 § 2, design 35 D10).
pub const MAX_EXEC_DENIED_PATHS: usize = 64;
/// The most bytes of one entry of either executable list (design 37 § 2): a path in the view on
/// `linux` has at most this many.
pub const MAX_EXEC_LIST_ENTRY_BYTES: usize = 4_095;
/// The most entries a capability snapshot's `withheld` holds (design 37 § 8): one for each fact,
/// cause and address [`WithheldFactName`], [`WithheldCause`] and [`WithheldAddress`] name.
pub const MAX_WITHHELD_FACTS: usize = 12;

/// The address of an exec start's allow-list, and of a refusal of it (design 37 § 2 and § 6). A
/// session start checks its `exec` with the exec start's function, so it has the same address.
pub const EXEC_SUBPATHS_ADDRESS: &str = "sandbox.exec_subpaths";
/// The address of an exec start's deny-list, and of a refusal of it (design 37 § 2 and § 6).
pub const EXEC_DENIED_PATHS_ADDRESS: &str = "sandbox.exec_denied_paths";

/// Checks the lexical rules of the two executable lists of a start's `sandbox` that a schema
/// states (design 37 § 2): at most [`MAX_EXEC_SUBPATHS`] and [`MAX_EXEC_DENIED_PATHS`] entries,
/// no entry empty or longer than [`MAX_EXEC_LIST_ENTRY_BYTES`] bytes, and no entry twice in one
/// list. The allow-list is checked first. Every rule decided by place or by the view is the
/// driver's (design 37 § 6), and a present, empty allow-list is
/// [`EXEC_SANDBOX_EXEC_SUBPATHS_EMPTY`], which the daemon answers after this.
///
/// # Errors
///
/// [`WireValidationError::ExecListExceeded`], [`WireValidationError::ExecListEntryInvalid`] or
/// [`WireValidationError::ExecListEntryDuplicate`], each with the member's address. The daemon
/// answers all three `request.schema-invalid` (422).
pub fn validate_exec_lists(sandbox: &ConfinementRequest) -> Result<(), WireValidationError> {
    let lists = [
        (
            sandbox.exec_subpaths.as_deref().unwrap_or_default(),
            MAX_EXEC_SUBPATHS,
            EXEC_SUBPATHS_ADDRESS,
        ),
        (
            sandbox.exec_denied_paths.as_slice(),
            MAX_EXEC_DENIED_PATHS,
            EXEC_DENIED_PATHS_ADDRESS,
        ),
    ];
    for (entries, bound, address) in lists {
        if entries.len() > bound {
            return Err(WireValidationError::ExecListExceeded { address });
        }
        if entries
            .iter()
            .any(|entry| entry.is_empty() || entry.len() > MAX_EXEC_LIST_ENTRY_BYTES)
        {
            return Err(WireValidationError::ExecListEntryInvalid { address });
        }
        if entries.iter().collect::<BTreeSet<_>>().len() != entries.len() {
            return Err(WireValidationError::ExecListEntryDuplicate { address });
        }
    }
    Ok(())
}

/// A start's allow-list is present and empty (design 37 § 3).
pub const EXEC_SANDBOX_EXEC_SUBPATHS_EMPTY: &str = "exec.sandbox-exec-subpaths-empty";
/// A start names a deny entry and no allow-list (design 35 D13, design 37 § 6).
pub const CONFINEMENT_EXEC_DENIED_PATHS_WITHOUT_SUBPATHS: &str =
    "confinement.exec-denied-paths-without-subpaths";
/// An entry or the program the view cannot carry (design 35 § 12, design 37 § 6).
pub const EXEC_SANDBOX_PATH_UNREPRESENTABLE: &str = "exec.sandbox-path-unrepresentable";
/// An absolute entry outside the locations a list may name (design 35, design 37 § 6).
pub const EXEC_SANDBOX_EXEC_SUBPATH_UNDECLARED: &str = "exec.sandbox-exec-subpath-undeclared";
/// The program lies in a denied path or is a denied file (design 35 § 8, design 37 § 6).
pub const EXEC_SANDBOX_PROGRAM_UNLISTED: &str = "exec.sandbox-program-unlisted";
/// A place the start needs cannot be established (design 35 D26 and D30, design 37 § 6).
pub const EXEC_SANDBOX_PLACE_UNSERVED: &str = "exec.sandbox-place-unserved";

/// One refusal a start that names an executable list can earn (design 37 § 6): its code, its
/// status, every wire address it is answered at, and its message where the message is a fixed
/// text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecListRefusal {
    pub code: &'static str,
    pub status: u16,
    /// Each address it is answered at; a session start has the exec start's.
    pub addresses: &'static [&'static str],
    /// The fixed message, or `None` where the message is computed (row 4,
    /// [`exec_lists_fact_refusal`]) or is the driver's and names a path of the run's view (rows
    /// 6 to 9).
    pub message: Option<&'static str>,
}

/// Rows 2 to 9 of design 37 § 6, amended, in that order. Rows 2 to 4 are the daemon's, for every
/// driver; rows 5 to 9 are the host driver's, answered before dispatch. The one place the set is
/// written down: the bundle check holds each vector to its row.
pub const EXEC_LIST_REFUSALS: [ExecListRefusal; 8] = [
    ExecListRefusal {
        code: EXEC_SANDBOX_EXEC_SUBPATHS_EMPTY,
        status: 422,
        addresses: &[EXEC_SUBPATHS_ADDRESS],
        message: Some("An executable allow-list names at least one entry."),
    },
    ExecListRefusal {
        code: CONFINEMENT_EXEC_DENIED_PATHS_WITHOUT_SUBPATHS,
        status: 422,
        addresses: &[EXEC_DENIED_PATHS_ADDRESS],
        message: Some("An executable deny-list holds only beside an executable allow-list."),
    },
    ExecListRefusal {
        code: CONFINEMENT_FACT_UNSERVED,
        status: UnservedRefusal::STATUS,
        addresses: &[EXEC_SUBPATHS_ADDRESS, EXEC_DENIED_PATHS_ADDRESS],
        message: None,
    },
    ExecListRefusal {
        code: SESSION_PTY_UNSERVED,
        status: UnservedRefusal::STATUS,
        addresses: &["mode"],
        message: Some(
            "A run held to an executable list is given no controlling terminal: taking one needs \
             a program before the helper, and nothing runs in the run's view before the list is \
             applied.",
        ),
    },
    ExecListRefusal {
        code: EXEC_SANDBOX_PATH_UNREPRESENTABLE,
        status: 422,
        addresses: &[
            EXEC_SUBPATHS_ADDRESS,
            EXEC_DENIED_PATHS_ADDRESS,
            "argv",
            "read_only_roots",
            "read_only_files",
            "writable_roots",
            "workspace",
        ],
        message: None,
    },
    ExecListRefusal {
        code: EXEC_SANDBOX_EXEC_SUBPATH_UNDECLARED,
        status: 422,
        addresses: &[EXEC_SUBPATHS_ADDRESS, EXEC_DENIED_PATHS_ADDRESS],
        message: None,
    },
    ExecListRefusal {
        code: EXEC_SANDBOX_PROGRAM_UNLISTED,
        status: 422,
        addresses: &["argv"],
        message: None,
    },
    ExecListRefusal {
        code: EXEC_SANDBOX_PLACE_UNSERVED,
        status: UnservedRefusal::STATUS,
        addresses: &[
            EXEC_SUBPATHS_ADDRESS,
            EXEC_DENIED_PATHS_ADDRESS,
            "argv",
            "read_only_roots",
            "read_only_files",
            "writable_roots",
            "workspace",
        ],
        message: None,
    },
];

/// Row 4 of design 37 § 6: the refusal a start that names an executable list earns when the
/// snapshot it names does not prove the list's fact (§ 5), with the address and the message, or
/// `None` when every named list's fact is proved. The allow-list is read first. The message is
/// the sentence [`confinement_requires_refusal`] writes for the property. A present allow-list
/// requires `confinement.exec-subpaths` and a non-empty deny-list `confinement.exec-denied-paths`,
/// whether or not `requires` names them.
#[must_use]
pub fn exec_lists_fact_refusal(
    sandbox: &ConfinementRequest,
    facts: &CapabilityFacts,
) -> Option<(ExecListRefusal, &'static str, String)> {
    let [_, _, row, ..] = EXEC_LIST_REFUSALS;
    let [_, fact_row] = CONFINEMENT_UNSERVED_REFUSALS;
    [
        (
            sandbox.exec_subpaths.is_some(),
            ConfinementProperty::ExecSubpaths,
            EXEC_SUBPATHS_ADDRESS,
        ),
        (
            !sandbox.exec_denied_paths.is_empty(),
            ConfinementProperty::ExecDeniedPaths,
            EXEC_DENIED_PATHS_ADDRESS,
        ),
    ]
    .into_iter()
    .find(|(named, property, _)| *named && !facts.proves(*property))
    .map(|(_, property, address)| {
        (
            row,
            address,
            fact_row.message.replace("{name}", property.name()),
        )
    })
}

/// A fact a capability snapshot's `withheld` gives a cause for (design 37 § 8), written as its
/// fact name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum WithheldFactName {
    #[serde(rename = "confinement.exec-subpaths")]
    ExecSubpaths,
    #[serde(rename = "confinement.exec-denied-paths")]
    ExecDeniedPaths,
}

impl WithheldFactName {
    /// Every fact, in [`ConfinementProperty::ALL`]'s order: the order entries are written in.
    pub const ALL: [Self; 2] = [Self::ExecSubpaths, Self::ExecDeniedPaths];

    /// The fact name, as `facts` and `withheld` write it.
    #[must_use]
    pub const fn fact(self) -> &'static str {
        self.property().fact()
    }

    /// The property whose fact this is.
    #[must_use]
    pub const fn property(self) -> ConfinementProperty {
        match self {
            Self::ExecSubpaths => ConfinementProperty::ExecSubpaths,
            Self::ExecDeniedPaths => ConfinementProperty::ExecDeniedPaths,
        }
    }
}

/// Why a fact was withheld (design 37 § 8, design 35 D27).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WithheldCause {
    /// A path of the open lies on a file-system type outside the served list.
    FileSystemUnlisted,
    /// The kernel reports no mount ID for a path of the open.
    MountIdUnreported,
}

impl WithheldCause {
    /// Every cause, in the order entries are written in.
    pub const ALL: [Self; 2] = [Self::FileSystemUnlisted, Self::MountIdUnreported];

    /// The wire word.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::FileSystemUnlisted => "file-system-unlisted",
            Self::MountIdUnreported => "mount-id-unreported",
        }
    }
}

/// The configuration field whose path caused a fact to be withheld (design 37 § 8). A field is
/// named, never its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum WithheldAddress {
    #[serde(rename = "config.exec_gate")]
    ExecGate,
    #[serde(rename = "config.workspace_root")]
    WorkspaceRoot,
    #[serde(rename = "config.writable_roots")]
    WritableRoots,
}

impl WithheldAddress {
    /// Every address, in the order entries are written in.
    pub const ALL: [Self; 3] = [Self::ExecGate, Self::WorkspaceRoot, Self::WritableRoots];

    /// The wire word.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ExecGate => "config.exec_gate",
            Self::WorkspaceRoot => "config.workspace_root",
            Self::WritableRoots => "config.writable_roots",
        }
    }
}

/// One entry of a capability snapshot's `withheld` (design 37 § 8): a closed object of three
/// closed values. Entries order by fact, then address, then cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WithheldFact {
    pub fact: WithheldFactName,
    pub cause: WithheldCause,
    pub address: WithheldAddress,
}

impl Ord for WithheldFact {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.fact, self.address, self.cause).cmp(&(other.fact, other.address, other.cause))
    }
}

impl PartialOrd for WithheldFact {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// A snapshot's `withheld` from the entries a driver kept: each distinct entry once, in the
/// order fact, address, cause (design 37 § 8). It holds at most [`MAX_WITHHELD_FACTS`] entries
/// whatever was kept, and is empty, so absent from the snapshot, when nothing was.
#[must_use]
pub fn withheld_facts(entries: impl IntoIterator<Item = WithheldFact>) -> Vec<WithheldFact> {
    entries
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityFacts {
    #[serde(rename = "events.pull", skip_serializing_if = "Option::is_none")]
    pub events_pull: Option<bool>,
    #[serde(rename = "events.stream", skip_serializing_if = "Option::is_none")]
    pub events_stream: Option<bool>,
    #[serde(
        rename = "events.retention-events",
        skip_serializing_if = "Option::is_none"
    )]
    pub events_retention_events: Option<u64>,
    #[serde(rename = "operation.ledger-subject-max-rows")]
    pub operation_ledger_subject_max_rows: u64,
    #[serde(rename = "operation.ledger-subject-max-bytes")]
    pub operation_ledger_subject_max_bytes: u64,
    #[serde(rename = "operation.ledger-global-max-rows")]
    pub operation_ledger_global_max_rows: u64,
    #[serde(rename = "operation.ledger-global-max-bytes")]
    pub operation_ledger_global_max_bytes: u64,
    /// The bytes of compact JSON the operation ledger records for one success result, the figure
    /// a start of an exec, a session or a host process and a v1 file write or delete is decided
    /// against (ADR 0053 decision 4). Always stated, and required from bundle `0.28.0`. A machine
    /// an earlier bundle states has no such member and reads with
    /// [`OPERATION_RESULT_MAX_JSON_BYTES`], the figure every daemon of that source served.
    #[serde(
        rename = "operation.result-max-json-bytes",
        default = "operation_result_max_json_bytes"
    )]
    pub operation_result_max_json_bytes: u64,
    #[serde(rename = "leases.explicit", skip_serializing_if = "Option::is_none")]
    pub leases_explicit: Option<bool>,
    #[serde(
        rename = "leases.clock-tolerance-ms",
        skip_serializing_if = "Option::is_none"
    )]
    pub leases_clock_tolerance_ms: Option<u64>,
    #[serde(
        rename = "workspace.guarded-io",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_guarded_io: Option<bool>,
    #[serde(
        rename = "workspace.openat2-beneath",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_openat2_beneath: Option<bool>,
    #[serde(
        rename = "workspace.atomic-replace",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_atomic_replace: Option<bool>,
    #[serde(
        rename = "workspace.max-current",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_max_current: Option<u64>,
    #[serde(
        rename = "workspace.max-file-bytes",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_max_file_bytes: Option<u64>,
    #[serde(
        rename = "workspace.read-limit-bytes",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_read_limit_bytes: Option<u64>,
    #[serde(
        rename = "workspace.list-limit-items",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_list_limit_items: Option<u32>,
    #[serde(
        rename = "workspace.storage-quota",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_storage_quota: Option<StorageQuotaFacts>,
    #[serde(rename = "workspace.git", skip_serializing_if = "Option::is_none")]
    pub workspace_git: Option<bool>,
    #[serde(rename = "exec.argv-only", skip_serializing_if = "Option::is_none")]
    pub exec_argv_only: Option<bool>,
    #[serde(rename = "exec.namespaces", skip_serializing_if = "Option::is_none")]
    pub exec_namespaces: Option<NamespaceFacts>,
    #[serde(rename = "exec.no-egress", skip_serializing_if = "Option::is_none")]
    pub exec_no_egress: Option<bool>,
    /// [`CONFINEMENT_NO_EGRESS_FACT`]: a connection from inside a run was observed to fail (ADR
    /// 0047 N5). Published only from that observation, never from configuration; absent otherwise,
    /// never `false`.
    #[serde(
        rename = "confinement.no-egress",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_no_egress: Option<bool>,
    /// The confinement families and mechanism-neutral properties the opened adapter proved
    /// (design 30 § 4.3, ADR 0048 D2 and D3): `true` when proved, absent otherwise, never `false`.
    /// One field per [`ConfinementFamily`] and [`ConfinementProperty`], in their `ALL` orders;
    /// [`CapabilityFacts::serves_family`] and [`CapabilityFacts::proves`] read them.
    #[serde(
        rename = "confinement.family.process-run",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_family_process_run: Option<bool>,
    #[serde(
        rename = "confinement.family.process-watch",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_family_process_watch: Option<bool>,
    #[serde(
        rename = "confinement.family.output-read",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_family_output_read: Option<bool>,
    #[serde(
        rename = "confinement.family.wait",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_family_wait: Option<bool>,
    #[serde(
        rename = "confinement.family.workspace",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_family_workspace: Option<bool>,
    #[serde(
        rename = "confinement.family.filesystem-view",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_family_filesystem_view: Option<bool>,
    #[serde(
        rename = "confinement.family.network-egress",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_family_network_egress: Option<bool>,
    #[serde(
        rename = "confinement.family.network-ingress",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_family_network_ingress: Option<bool>,
    #[serde(
        rename = "confinement.family.limits",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_family_limits: Option<bool>,
    #[serde(
        rename = "confinement.family.audit",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_family_audit: Option<bool>,
    #[serde(
        rename = "confinement.paths-are-host-paths",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_paths_are_host_paths: Option<bool>,
    #[serde(
        rename = "confinement.whole-tree-kill",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_whole_tree_kill: Option<bool>,
    #[serde(
        rename = "confinement.ipc-socket-allowlist",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_ipc_socket_allowlist: Option<bool>,
    #[serde(
        rename = "confinement.ipc-signals-contained",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_ipc_signals_contained: Option<bool>,
    #[serde(
        rename = "confinement.sealed-paths",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_sealed_paths: Option<bool>,
    #[serde(
        rename = "confinement.exec-subpaths",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_exec_subpaths: Option<bool>,
    #[serde(
        rename = "confinement.exec-denied-paths",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_exec_denied_paths: Option<bool>,
    #[serde(
        rename = "confinement.private-tmpdir",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub confinement_private_tmpdir: Option<bool>,
    #[serde(
        rename = "exec.workspace-scoped-write",
        skip_serializing_if = "Option::is_none"
    )]
    pub exec_workspace_scoped_write: Option<bool>,
    #[serde(rename = "exec.cgroup-limits", skip_serializing_if = "Option::is_none")]
    pub exec_cgroup_limits: Option<CgroupLimitFacts>,
    #[serde(rename = "exec.cgroup-kill", skip_serializing_if = "Option::is_none")]
    pub exec_cgroup_kill: Option<bool>,
    #[serde(
        rename = "exec.output-limit-bytes",
        skip_serializing_if = "Option::is_none"
    )]
    pub exec_output_limit_bytes: Option<u64>,
    #[serde(rename = "exec.max-current", skip_serializing_if = "Option::is_none")]
    pub exec_max_current: Option<u64>,
    #[serde(rename = "exec.signals", skip_serializing_if = "Option::is_none")]
    pub exec_signals: Option<Vec<Signal>>,
    #[serde(
        rename = "exec.inline-capsule",
        skip_serializing_if = "Option::is_none"
    )]
    pub exec_inline_capsule: Option<ExecutionCapsuleFacts>,
    #[serde(rename = "exec.scratch-quota", skip_serializing_if = "Option::is_none")]
    pub exec_scratch_quota: Option<ScratchQuotaFacts>,
    /// The served bound on declared read-only host roots ([`EXEC_READ_ONLY_ROOTS_FACT`], ADR 0010).
    ///
    /// Published with the confinement floor the bind rides on and the `openat2` resolution each
    /// root is pinned with, and absent exactly when one of them is: the daemon then refuses a
    /// start naming a root `exec.sandbox-unavailable` before dispatch, so no root is ever mounted
    /// by a host that does not publish this.
    #[serde(
        rename = "exec.read-only-roots",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub exec_read_only_roots: Option<ReadOnlyRootFacts>,
    /// The served bound on declared read-only host files (ADR 0033). Absent leaves every start
    /// that declares one `exec.read-only-files-unserved`.
    #[serde(
        rename = "exec.read-only-files",
        skip_serializing_if = "Option::is_none"
    )]
    pub exec_read_only_files: Option<ReadOnlyFileFacts>,
    /// Whether this driver starts a run in a requested working directory ([`EXEC_WORKDIR_FACT`],
    /// design 26 § 1).
    ///
    /// Published only by a driver that places the requested directory as the program's start
    /// directory and refuses one that is missing by name. Absent leaves every start that names a
    /// `workdir` `exec.workdir-unserved`; it never starts the program in `/workspace` instead.
    #[serde(
        rename = "exec.workdir",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub exec_workdir: Option<bool>,
    /// The operator-declared writable host root names this host serves
    /// ([`EXEC_WRITABLE_ROOTS_HOST_FACT`], ADR 0038 decision 5). Absent, or a list without the
    /// name, leaves a start naming that root `exec.writable-roots-host-unserved`.
    #[serde(
        rename = "exec.writable-roots.host",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub exec_writable_roots_host: Option<Vec<String>>,
    /// Whether this host binds a Git checkout workspace writable ([`EXEC_WRITABLE_ROOTS_GIT_FACT`],
    /// ADR 0038 decision 5). Absent leaves every start naming one
    /// `exec.writable-roots-git-unserved`.
    #[serde(
        rename = "exec.writable-roots.git",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub exec_writable_roots_git: Option<bool>,
    #[serde(
        rename = "exec.resource-usage",
        skip_serializing_if = "Option::is_none"
    )]
    pub exec_resource_usage: Option<ResourceUsageFacts>,
    #[serde(rename = "metrics.stream", skip_serializing_if = "Option::is_none")]
    pub metrics_stream: Option<MetricsStreamFacts>,
    /// The event stream's caps, lifetime and refusal ([`EVENTS_STREAM_BOUNDS_FACT`], ADR 0042).
    #[serde(
        rename = "events.stream-bounds",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub events_stream_bounds: Option<StreamBoundsFacts>,
    /// The metrics stream's caps, lifetime and refusal ([`METRICS_STREAM_BOUNDS_FACT`], ADR
    /// 0042). Published exactly when `metrics.stream` is.
    #[serde(
        rename = "metrics.stream-bounds",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub metrics_stream_bounds: Option<StreamBoundsFacts>,
    /// The session attachment's caps, lifetime and refusal
    /// ([`SESSIONS_ATTACHMENT_BOUNDS_FACT`], ADR 0042). Published exactly when exec is served.
    #[serde(
        rename = "sessions.attachment-bounds",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub sessions_attachment_bounds: Option<AttachmentBoundsFacts>,
    /// The apertures this deployment declared, by name and pinned destination (ADR 0013).
    ///
    /// Answers "what could this daemon ever reach" — deployment vocabulary, not secret material
    /// (`docs/design/04-security-and-isolation.md` § 6). Published **only** after the mechanism was
    /// exercised in a throwaway sandbox, never after reading configuration: configured intent is
    /// not a fact. Absent leaves every aperture request `unserved`, because a run that cannot get
    /// the aperture it asked for must not get a quieter one instead (invariant 3).
    #[serde(
        rename = "exec.egress-apertures",
        skip_serializing_if = "Option::is_none"
    )]
    pub exec_egress_apertures: Option<Vec<EgressApertureFact>>,
    /// The sorted names of the slots this driver can deliver sealed (ADR 0012).
    ///
    /// Names only — never a path, a length or a digest of a value — so adding or removing a slot
    /// moves the snapshot digest while **rotating a value moves nothing observable**. Published
    /// only from a probe that proved sealing and descriptor pass-through; absent otherwise, because
    /// a missing guarantee is a named refusal and never a weaker delivery (invariant 3).
    #[serde(rename = "secrets.slots", skip_serializing_if = "Option::is_none")]
    pub secrets_slots: Option<Vec<String>>,
    /// Whether this driver proved it can give a confined process a controlling terminal.
    ///
    /// Published **only** after a startup probe allocated a pty pair, made it controlling inside a
    /// throwaway sandbox and round-tripped a window size through the child — never from a constant
    /// and never from configuration (invariant 4, design 13). Absent leaves every `mode: "pty"`
    /// request `unserved` by name; it never falls back to pipes (invariant 3).
    #[serde(rename = "sessions.pty", skip_serializing_if = "Option::is_none")]
    pub sessions_pty: Option<bool>,
    #[serde(
        rename = "sessions.unrecorded",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub sessions_unrecorded: Option<bool>,
    #[serde(
        rename = "snapshot.provenance-events",
        skip_serializing_if = "Option::is_none"
    )]
    pub snapshot_provenance_events: Option<u64>,
    /// Whether this daemon serves host processes ([`PROCESS_HOST_FACT`], ADR 0036 S2).
    ///
    /// Published **only** when the delegated cgroup v2 subtree is usable for process cgroups and
    /// the listener is the personal Unix socket; never in a static-bearer TCP, hosted or network
    /// session posture. Absent leaves every start `process.host-unserved`; it never selects a
    /// confined profile instead, and no confined request ever becomes a host process.
    #[serde(
        rename = "process.host",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub process_host: Option<bool>,
    /// The bounds this daemon receives and unpacks an image archive within ([`IMAGE_ARCHIVE_FACT`],
    /// ADR 0055 decision 8).
    ///
    /// Published **only** after the open proved the store directory, `openat2` beneath it and a
    /// throwaway run on an image; absent otherwise, which refuses every image route and every
    /// start that names an image `image.archive-unserved` (invariant 3).
    #[serde(
        rename = "image.archive",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub image_archive: Option<ImageArchiveFacts>,
    /// Whether this daemon receives an OCI image as blobs by digest and unpacks it ([`IMAGE_OCI_FACT`],
    /// ADR 0059 decision 9, bundle `0.32.0`).
    ///
    /// Published **only** beside `image.archive`, after a throwaway OCI image was unpacked and a run
    /// read a file of it; absent otherwise, which refuses a create with `kind: "oci"`
    /// `image.oci-unserved` (invariant 3).
    #[serde(rename = "image.oci", default, skip_serializing_if = "Option::is_none")]
    pub image_oci: Option<bool>,
    /// Whether this daemon deploys a workload ([`WORKLOAD_SUPERVISED_FACT`], ADR 0056 decision 1,
    /// bundle `0.33.0`).
    ///
    /// Published **only** after the exec confinement facts were proved and a throwaway image-view
    /// run succeeded, never after reading configuration; absent on the portable lane and on the
    /// namespace driver, which refuses every deploy `workload.unserved` (invariant 3).
    #[serde(
        rename = "workload.supervised",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub workload_supervised: Option<bool>,
}

/// The value `operation.result-max-json-bytes` reads with from a machine that does not state it.
const fn operation_result_max_json_bytes() -> u64 {
    OPERATION_RESULT_MAX_JSON_BYTES
}

impl Default for CapabilityFacts {
    fn default() -> Self {
        Self {
            events_pull: None,
            events_stream: None,
            events_retention_events: None,
            operation_ledger_subject_max_rows: OPERATION_LEDGER_SUBJECT_MAX_ROWS,
            operation_ledger_subject_max_bytes: OPERATION_LEDGER_SUBJECT_MAX_BYTES,
            operation_ledger_global_max_rows: OPERATION_LEDGER_GLOBAL_MAX_ROWS,
            operation_ledger_global_max_bytes: OPERATION_LEDGER_GLOBAL_MAX_BYTES,
            operation_result_max_json_bytes: OPERATION_RESULT_MAX_JSON_BYTES,
            leases_explicit: None,
            leases_clock_tolerance_ms: None,
            workspace_guarded_io: None,
            workspace_openat2_beneath: None,
            workspace_atomic_replace: None,
            workspace_max_current: None,
            workspace_max_file_bytes: None,
            workspace_read_limit_bytes: None,
            workspace_list_limit_items: None,
            workspace_storage_quota: None,
            workspace_git: None,
            exec_argv_only: None,
            exec_namespaces: None,
            exec_no_egress: None,
            confinement_no_egress: None,
            confinement_family_process_run: None,
            confinement_family_process_watch: None,
            confinement_family_output_read: None,
            confinement_family_wait: None,
            confinement_family_workspace: None,
            confinement_family_filesystem_view: None,
            confinement_family_network_egress: None,
            confinement_family_network_ingress: None,
            confinement_family_limits: None,
            confinement_family_audit: None,
            confinement_paths_are_host_paths: None,
            confinement_whole_tree_kill: None,
            confinement_ipc_socket_allowlist: None,
            confinement_ipc_signals_contained: None,
            confinement_sealed_paths: None,
            confinement_exec_subpaths: None,
            confinement_exec_denied_paths: None,
            confinement_private_tmpdir: None,
            exec_workspace_scoped_write: None,
            exec_cgroup_limits: None,
            exec_cgroup_kill: None,
            exec_output_limit_bytes: None,
            exec_max_current: None,
            exec_signals: None,
            exec_inline_capsule: None,
            exec_scratch_quota: None,
            exec_read_only_roots: None,
            exec_read_only_files: None,
            exec_workdir: None,
            exec_writable_roots_host: None,
            exec_writable_roots_git: None,
            exec_resource_usage: None,
            metrics_stream: None,
            events_stream_bounds: None,
            metrics_stream_bounds: None,
            sessions_attachment_bounds: None,
            exec_egress_apertures: None,
            secrets_slots: None,
            sessions_pty: None,
            sessions_unrecorded: None,
            snapshot_provenance_events: None,
            process_host: None,
            image_archive: None,
            image_oci: None,
            workload_supervised: None,
        }
    }
}

impl CapabilityFacts {
    /// Whether the snapshot states the family served: its fact is present and `true`.
    #[must_use]
    pub const fn serves_family(&self, family: ConfinementFamily) -> bool {
        let fact = match family {
            ConfinementFamily::ProcessRun => self.confinement_family_process_run,
            ConfinementFamily::ProcessWatch => self.confinement_family_process_watch,
            ConfinementFamily::OutputRead => self.confinement_family_output_read,
            ConfinementFamily::Wait => self.confinement_family_wait,
            ConfinementFamily::Workspace => self.confinement_family_workspace,
            ConfinementFamily::FilesystemView => self.confinement_family_filesystem_view,
            ConfinementFamily::NetworkEgress => self.confinement_family_network_egress,
            ConfinementFamily::NetworkIngress => self.confinement_family_network_ingress,
            ConfinementFamily::Limits => self.confinement_family_limits,
            ConfinementFamily::Audit => self.confinement_family_audit,
        };
        matches!(fact, Some(true))
    }

    /// Whether the snapshot states the property proved: its fact is present and `true`.
    #[must_use]
    pub const fn proves(&self, property: ConfinementProperty) -> bool {
        let fact = match property {
            ConfinementProperty::PathsAreHostPaths => self.confinement_paths_are_host_paths,
            ConfinementProperty::WholeTreeKill => self.confinement_whole_tree_kill,
            ConfinementProperty::IpcSocketAllowlist => self.confinement_ipc_socket_allowlist,
            ConfinementProperty::IpcSignalsContained => self.confinement_ipc_signals_contained,
            ConfinementProperty::SealedPaths => self.confinement_sealed_paths,
            ConfinementProperty::ExecSubpaths => self.confinement_exec_subpaths,
            ConfinementProperty::ExecDeniedPaths => self.confinement_exec_denied_paths,
            ConfinementProperty::PrivateTmpdir => self.confinement_private_tmpdir,
        };
        matches!(fact, Some(true))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageQuotaFacts {
    pub allocation_unit_bytes: u64,
    pub max_bytes: u64,
    pub max_inodes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScratchQuotaFacts {
    pub mount: String,
    pub allocation_unit_bytes: u64,
    pub max_bytes: u64,
    pub max_inodes: u64,
}

/// The served bound on declared read-only host roots (ADR 0010): at most [`MAX_READ_ONLY_ROOTS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlyRootFacts {
    pub max_roots: u32,
}

/// The served bound on declared read-only host files (ADR 0033).
///
/// Published only after a startup probe bound a pinned regular file read-only in a throwaway
/// sandbox, executed it, failed to write it and found none of its siblings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlyFileFacts {
    pub max_files: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // Each independently probed counter is a wire-visible fact.
pub struct ResourceUsageFacts {
    pub wall_time: bool,
    pub cpu_time: bool,
    pub memory_current: bool,
    pub memory_peak: bool,
    pub processes_current: bool,
    pub processes_peak: bool,
    pub process_limit_hits: bool,
    pub memory_oom_kills: bool,
    /// `false` where the exec cgroups lack the io controller: every usage record then omits
    /// `io_read_bytes` and `io_write_bytes` (ADR 0032, bundle `0.18.0`).
    pub block_io: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsStreamFacts {
    pub sample_interval_ms: u64,
    pub latest_wins: bool,
    pub replay: bool,
}

/// The caps, lifetime and refusal of one stream family (ADR 0042): `events.stream-bounds` and
/// `metrics.stream-bounds`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamBoundsFacts {
    pub per_subject: u32,
    pub global: u32,
    pub lifetime_ms: u64,
    pub refusal: String,
}

impl StreamBoundsFacts {
    /// The published bounds of the event stream.
    #[must_use]
    pub fn events() -> Self {
        Self {
            per_subject: EVENT_STREAMS_PER_SUBJECT,
            global: EVENT_STREAMS_GLOBAL,
            lifetime_ms: UPGRADED_STREAM_LIFETIME_MS,
            refusal: EVENT_STREAM_CAPACITY.to_owned(),
        }
    }

    /// The published bounds of the metrics stream.
    #[must_use]
    pub fn metrics() -> Self {
        Self {
            per_subject: METRICS_STREAMS_PER_SUBJECT,
            global: METRICS_STREAMS_GLOBAL,
            lifetime_ms: UPGRADED_STREAM_LIFETIME_MS,
            refusal: METRICS_STREAM_CAPACITY.to_owned(),
        }
    }
}

/// The caps, lifetime and refusal of the session attachment (ADR 0042):
/// `sessions.attachment-bounds`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentBoundsFacts {
    pub per_subject: u32,
    pub per_session: u32,
    pub global: u32,
    pub lifetime_ms: u64,
    pub refusal: String,
}

impl AttachmentBoundsFacts {
    /// The published bounds of the session attachment.
    #[must_use]
    pub fn sessions() -> Self {
        Self {
            per_subject: SESSION_ATTACHMENTS_PER_SUBJECT,
            per_session: SESSION_ATTACHMENTS_PER_SESSION,
            global: SESSION_ATTACHMENTS_GLOBAL,
            lifetime_ms: UPGRADED_STREAM_LIFETIME_MS,
            refusal: SESSION_ATTACHMENT_CAPACITY.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionCapsuleFacts {
    pub mount: String,
    pub max_files: u32,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // This mirrors the closed contract fact object exactly.
#[serde(deny_unknown_fields)]
pub struct NamespaceFacts {
    pub user: bool,
    pub mount: bool,
    pub pid: bool,
    pub ipc: bool,
    pub uts: bool,
    pub network: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CgroupLimitFacts {
    pub processes: bool,
    pub memory: bool,
    pub cpu: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OperationState {
    Refused,
    Accepted,
    Unknown,
    Terminal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum OperationOutcome {
    Success { result: Value },
    Error { error: ErrorDetail },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationRecord {
    pub operation: String,
    pub operation_kind: String,
    pub request_hash: String,
    pub state: OperationState,
    pub accepted_at: Option<DateTime<Utc>>,
    pub terminal_at: Option<DateTime<Utc>>,
    pub capability_snapshot: Option<String>,
    pub actor: String,
    pub principal: Option<String>,
    pub resource: Option<String>,
    pub outcome: Option<OperationOutcome>,
    /// The declared grant this operation ran under, verbatim from a verified delegated context.
    ///
    /// Absent when no context was presented, which is every operation a `0.6.0` client sends: the
    /// member is skipped rather than serialized as `null`, so an unattributed row is byte-for-byte
    /// the row `0.6.0` produced (ADR 0011; invariant 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_ref: Option<String>,
    /// The initiating platform principal, verbatim from a verified delegated context.
    ///
    /// Deliberately **not** `principal`, which keeps its `pid:` meaning: collapsing the local
    /// process and the platform principal into one field is the confusion design 06 § 2 forbids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_principal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum WireValidationError {
    #[error("request query does not match its route-specific shape")]
    InvalidQueryShape,
    #[error("digest is not lowercase SHA-256")]
    InvalidDigest,
    #[error("content is not canonical base64")]
    InvalidBase64,
    #[error("path is not a safe relative workspace path")]
    InvalidPath,
    #[error("path exceeds the maximum component depth")]
    InvalidPathDepth,
    #[error("operation id is invalid")]
    InvalidOperationId,
    #[error("request contains a floating-point number")]
    FloatingPoint,
    #[error("request contains an unsupported JSON number")]
    UnsupportedNumber,
    #[error("execution capsule is outside the closed bounds")]
    InvalidCapsuleBounds,
    #[error("execution capsule files are not in canonical path order")]
    InvalidCapsuleOrder,
    #[error("execution capsule digest is not canonical SHA-256")]
    InvalidCapsuleDigest,
    #[error("execution capsule entrypoint is not an executable file")]
    InvalidCapsuleEntrypoint,
    #[error("execution capsule file content does not match its digest")]
    CapsuleContentMismatch,
    #[error("event fields do not select one closed event schema branch")]
    InvalidEventShape,
    #[error("declared read-only roots are outside the closed bounds")]
    InvalidReadOnlyRootBounds,
    #[error("a declared read-only root path is not absolute and canonical")]
    InvalidReadOnlyRootPath,
    #[error("a declared read-only root mount collides with one substrate owns")]
    ReservedReadOnlyRootMount,
    #[error("two declared read-only roots name the same mount point")]
    DuplicateReadOnlyRootMount,
    #[error("two declared read-only root mount trees overlap")]
    OverlappingReadOnlyRootMount,
    #[error("declared read-only files are outside the closed bounds")]
    InvalidReadOnlyFileBounds,
    #[error("a declared read-only file path is not absolute and canonical")]
    InvalidReadOnlyFilePath,
    #[error("a declared read-only file mount collides with one substrate owns")]
    ReservedReadOnlyFileMount,
    #[error("a declared read-only file mount overlaps a declared root or another file")]
    OverlappingReadOnlyFileMount,
    #[error("two declared read-only files name the same mount point")]
    DuplicateReadOnlyFileMount,
    #[error("writable workspace subtrees are outside the closed bounds")]
    InvalidWorkspaceAccessBounds,
    #[error("a writable workspace subtree is not a safe relative path")]
    InvalidWorkspaceWritableSubtree,
    #[error("writable workspace subtrees are not in canonical order")]
    NonCanonicalWorkspaceWritableSubtrees,
    #[error("two writable workspace subtree trees overlap")]
    OverlappingWorkspaceWritableSubtrees,
    #[error("named secret slots are outside the closed bounds")]
    InvalidSecretSlotBounds,
    #[error("a named secret slot is not a legal slot name")]
    InvalidSecretSlotName,
    #[error("a secret slot descriptor is outside the closed range")]
    InvalidSecretSlotDescriptor,
    #[error("two named secret slots ask for the same descriptor")]
    DuplicateSecretSlotDescriptor,
    #[error("one secret slot is named twice in the same start")]
    DuplicateSecretSlotName,
    #[error("the selected egress aperture is not a legal aperture name")]
    InvalidApertureName,
    #[error("an egress aperture name carries a destination where a name belongs")]
    ApertureDestinationInRequest,
    #[error("an egress aperture selection carries a declared byte ceiling")]
    ApertureCeilingInRequest,
    #[error("a network mode and an egress aperture selection disagree")]
    ApertureModeMismatch,
    #[error("execution capsule manifest does not match its digest")]
    CapsuleManifestMismatch,
    #[error("a session window is absent, unwanted, or outside the closed cell bounds")]
    InvalidSessionWindow,
    #[error("the working directory is not an absolute, lexically normal path within its bound")]
    WorkdirInvalid,
    #[error("the working directory is not at or beneath a mount this start places")]
    WorkdirOutsideMounts,
    #[error("an aperture list names fewer than two apertures")]
    AperturesTooFew,
    #[error("an aperture list names more apertures than one run may select")]
    AperturesTooMany,
    #[error("an aperture list names one aperture twice")]
    ApertureListedTwice,
    #[error("a start declares more writable roots than one run may hold")]
    WritableRootsExceeded,
    #[error("a writable root is not named by a root name or a workspace id")]
    WritableRootNameInvalid,
    #[error("a writable root mount is not an absolute, canonical path within its bounds")]
    WritableRootMountInvalid,
    #[error("a writable root mount takes a reserved path")]
    WritableRootMountReserved,
    #[error("two writable roots name the same mount")]
    WritableRootMountDuplicate,
    #[error("a writable root mount nests with another writable root or a read-only mount")]
    WritableRootMountOverlap,
    #[error("writable host root {name} is not served by this host")]
    WritableRootHostUnserved { name: String },
    #[error("writable Git root {workspace} is not served by this host")]
    WritableRootGitUnserved { workspace: String },
    #[error("a confinement requirement names no family or property, or carries an empty list")]
    ConfinementRequiresEmpty,
    #[error("a confinement requirement names one family or property twice")]
    ConfinementRequiresDuplicate,
    #[error("the executable list at {address} holds more entries than its bound")]
    ExecListExceeded { address: &'static str },
    #[error("the executable list at {address} holds an empty entry or one longer than its bound")]
    ExecListEntryInvalid { address: &'static str },
    #[error("the executable list at {address} names one entry twice")]
    ExecListEntryDuplicate { address: &'static str },
    #[error("a file change carries a text longer than its schema admits")]
    FileTextBounds,
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Whether `byte` is admitted in an operation identifier by [`validate_operation_id`]: an ASCII
/// letter or digit, `_` or `-`. Each is one byte of JSON.
#[must_use]
pub const fn is_operation_id_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

/// Validates a caller-minted operation identifier.
///
/// # Errors
///
/// Returns [`WireValidationError::InvalidOperationId`] when the identifier is out of bounds.
pub fn validate_operation_id(value: &str) -> Result<(), WireValidationError> {
    if (16..=MAX_OPERATION_ID_CHARS).contains(&value.len())
        && value.bytes().all(is_operation_id_byte)
    {
        Ok(())
    } else {
        Err(WireValidationError::InvalidOperationId)
    }
}

/// Validates a relative path before it reaches a host driver.
///
/// # Errors
///
/// Returns [`WireValidationError::InvalidPath`] for absolute, ambiguous, or over-deep paths.
pub fn validate_relative_path(value: &str) -> Result<(), WireValidationError> {
    if value.is_empty() || value.starts_with('/') || value.contains('\0') || value.contains('\\') {
        return Err(WireValidationError::InvalidPath);
    }
    let mut depth = 0;
    for component in value.split('/') {
        if component.is_empty() || matches!(component, "." | "..") {
            return Err(WireValidationError::InvalidPath);
        }
        depth += 1;
        if depth > MAX_PATH_DEPTH {
            return Err(WireValidationError::InvalidPathDepth);
        }
    }
    Ok(())
}

/// The path that names a workspace's own root directory on the v1 directory page (ADR 0052).
pub const WORKSPACE_ROOT_DIRECTORY: &str = ".";

/// Validates the path of a v1 directory page: every path [`validate_relative_path`] admits, and
/// exactly [`WORKSPACE_ROOT_DIRECTORY`] beside them, which lists the workspace's root (ADR 0052).
///
/// `.` is admitted as the whole path only: a `.` or `..` component of a longer path is still
/// refused, and so is the empty path. No other file address admits it. A read in file mode, a
/// write, a delete and every v2 file route are held to [`validate_relative_path`].
///
/// # Errors
///
/// The errors of [`validate_relative_path`].
pub fn validate_directory_address(value: &str) -> Result<(), WireValidationError> {
    if value == WORKSPACE_ROOT_DIRECTORY {
        return Ok(());
    }
    validate_relative_path(value)
}

/// Computes the canonical identity of an execution-capsule manifest.
///
/// The hash covers a domain tag, entrypoint, and each already path-sorted file's path, role,
/// executable bit, and lowercase content digest. Every field is prefixed by a four-byte big-endian
/// length. File bytes are covered through their independently verified digest.
///
/// # Errors
///
/// Returns a typed validation error for invalid paths, order, bounds, digests, or entrypoint.
pub fn canonical_execution_capsule_hash(
    entrypoint: &str,
    files: &[ExecutionCapsuleFile],
) -> Result<String, WireValidationError> {
    validate_relative_path(entrypoint)?;
    let max_files = usize::try_from(MAX_EXECUTION_CAPSULE_FILES)
        .map_err(|_| WireValidationError::InvalidCapsuleBounds)?;
    if files.is_empty() || files.len() > max_files {
        return Err(WireValidationError::InvalidCapsuleBounds);
    }
    let mut previous: Option<&str> = None;
    let mut found_entrypoint = false;
    let mut framed = Vec::with_capacity(files.len().saturating_mul(160));
    append_framed(&mut framed, EXECUTION_CAPSULE_HASH_DOMAIN.as_bytes())?;
    append_framed(&mut framed, entrypoint.as_bytes())?;
    for file in files {
        validate_relative_path(&file.path)?;
        if previous.is_some_and(|value| value >= file.path.as_str()) {
            return Err(WireValidationError::InvalidCapsuleOrder);
        }
        if !is_canonical_sha256(&file.sha256) {
            return Err(WireValidationError::InvalidCapsuleDigest);
        }
        found_entrypoint |= file.path == entrypoint && file.executable;
        append_framed(&mut framed, file.path.as_bytes())?;
        append_framed(&mut framed, file.role.as_str().as_bytes())?;
        append_framed(&mut framed, if file.executable { b"1" } else { b"0" })?;
        append_framed(&mut framed, file.sha256.as_bytes())?;
        previous = Some(&file.path);
    }
    if !found_entrypoint {
        return Err(WireValidationError::InvalidCapsuleEntrypoint);
    }
    Ok(hex::encode(Sha256::digest(framed)))
}

/// The mount points substrate owns and a caller may not take (ADR 0010).
///
/// A root landing on one of these would either shadow the read-only base system the process needs
/// or the workspace it is supposed to write to. Refused rather than re-pointed: a caller who asked
/// for `/usr` meant something, and quietly moving it elsewhere would run a different request.
pub const RESERVED_MOUNTS: [&str; 9] = [
    "/",
    "/usr",
    "/bin",
    "/lib",
    "/lib64",
    "/proc",
    "/dev",
    "/tmp",
    "/workspace",
];

/// A host directory admitted read-only inside a confined process (ADR 0010).
///
/// Both halves are the caller's: which directory, and where it appears. Substrate knows nothing
/// about what is in it — a toolchain, a package registry, a data set — and deliberately does not,
/// because the moment it did it would carry one client's vendor semantics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlyRoot {
    /// The host directory, absolute and canonical.
    pub host_path: String,
    /// Where it appears inside, absolute and canonical.
    pub mount: String,
}

/// Checks a start's declared roots against every rule ADR 0010 names.
///
/// # Errors
///
/// Returns the rule that was broken. **Nothing is adjusted**: a root that cannot be mounted as
/// asked refuses the dispatch, because a request silently re-pointed is a different request and the
/// caller would have no way to tell.
pub fn validate_read_only_roots(roots: &[ReadOnlyRoot]) -> Result<(), WireValidationError> {
    if roots.len() > MAX_READ_ONLY_ROOTS as usize {
        return Err(WireValidationError::InvalidReadOnlyRootBounds);
    }
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for root in roots {
        if !is_absolute_canonical(&root.host_path) || !is_absolute_canonical(&root.mount) {
            return Err(WireValidationError::InvalidReadOnlyRootPath);
        }
        if collides_with_owned_mount(&root.mount) {
            return Err(WireValidationError::ReservedReadOnlyRootMount);
        }
        if !seen.insert(root.mount.as_str()) {
            return Err(WireValidationError::DuplicateReadOnlyRootMount);
        }
        if seen.iter().any(|other| {
            *other != root.mount
                && (is_path_beneath(other, &root.mount) || is_path_beneath(&root.mount, other))
        }) {
            return Err(WireValidationError::OverlappingReadOnlyRootMount);
        }
    }
    Ok(())
}

/// Whether a caller's mount point equals, lies beneath or contains a mount substrate owns.
fn collides_with_owned_mount(mount: &str) -> bool {
    RESERVED_MOUNTS
        .iter()
        .copied()
        .chain([
            EXECUTION_CAPSULE_MOUNT,
            EXEC_SCRATCH_MOUNT,
            APERTURE_HOSTS_PATH,
            APERTURE_CA_BUNDLE_PATH,
        ])
        .any(|owned| {
            mount == owned
                || (owned != "/"
                    && (is_path_beneath(mount, owned) || is_path_beneath(owned, mount)))
        })
}

/// A single host file admitted read-only inside a confined process (ADR 0033).
///
/// The file counterpart of [`ReadOnlyRoot`]: one program or one configuration file at one mount,
/// and nothing else from the directory it lives in. Substrate knows nothing about what it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlyFile {
    /// The host file, absolute and canonical; a regular file reached without any symlink.
    pub host_path: String,
    /// Where it appears inside, absolute and canonical.
    pub mount: String,
}

/// Checks a start's declared files against every lexical rule ADR 0033 names.
///
/// `roots` are the same start's declared roots: a file may not land on, beneath or above one.
/// Whether the host path exists, is a regular file and is reached without a symlink are the
/// driver's questions, because this crate performs no I/O.
///
/// # Errors
///
/// Returns the first rule that was broken; [`read_only_file_refusal`] names its code. **Nothing is
/// adjusted**: a file that cannot be bound as asked refuses the dispatch.
pub fn validate_read_only_files(
    files: &[ReadOnlyFile],
    roots: &[ReadOnlyRoot],
) -> Result<(), WireValidationError> {
    if files.len() > MAX_READ_ONLY_FILES as usize {
        return Err(WireValidationError::InvalidReadOnlyFileBounds);
    }
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for file in files {
        if !is_bounded_file_path(&file.host_path) || !is_bounded_file_path(&file.mount) {
            return Err(WireValidationError::InvalidReadOnlyFilePath);
        }
        if collides_with_owned_mount(&file.mount) {
            return Err(WireValidationError::ReservedReadOnlyFileMount);
        }
        if roots.iter().any(|root| {
            root.mount == file.mount
                || is_path_beneath(&file.mount, &root.mount)
                || is_path_beneath(&root.mount, &file.mount)
        }) {
            return Err(WireValidationError::OverlappingReadOnlyFileMount);
        }
        if !seen.insert(file.mount.as_str()) {
            return Err(WireValidationError::DuplicateReadOnlyFileMount);
        }
        if seen
            .iter()
            .any(|other| is_path_beneath(other, &file.mount) || is_path_beneath(&file.mount, other))
        {
            return Err(WireValidationError::OverlappingReadOnlyFileMount);
        }
    }
    Ok(())
}

/// The published refusal code for a lexical read-only file rule (ADR 0033), or `None` for any
/// other validation error.
#[must_use]
pub const fn read_only_file_refusal(error: &WireValidationError) -> Option<&'static str> {
    match error {
        WireValidationError::InvalidReadOnlyFileBounds => Some(READ_ONLY_FILES_EXCEEDED),
        WireValidationError::InvalidReadOnlyFilePath => Some(READ_ONLY_FILE_PATH_INVALID),
        WireValidationError::ReservedReadOnlyFileMount => Some(READ_ONLY_FILE_MOUNT_RESERVED),
        WireValidationError::OverlappingReadOnlyFileMount => Some(READ_ONLY_FILE_MOUNT_OVERLAP),
        WireValidationError::DuplicateReadOnlyFileMount => Some(READ_ONLY_FILE_MOUNT_DUPLICATE),
        _ => None,
    }
}

/// Checks the closed, lexical portion of ADR 0023's workspace access contract.
///
/// Host-side existence and symlink checks follow separately because this crate performs no I/O.
///
/// # Errors
///
/// Returns the first bound, path, order, duplicate or overlap violation.
pub fn validate_workspace_access(access: &WorkspaceAccess) -> Result<(), WireValidationError> {
    let WorkspaceAccess::Scoped { writable_subtrees } = access else {
        return Ok(());
    };
    if writable_subtrees.is_empty()
        || writable_subtrees.len() > MAX_WORKSPACE_WRITABLE_SUBTREES as usize
    {
        return Err(WireValidationError::InvalidWorkspaceAccessBounds);
    }
    let mut previous: Option<&str> = None;
    for subtree in writable_subtrees {
        validate_relative_path(subtree)
            .map_err(|_| WireValidationError::InvalidWorkspaceWritableSubtree)?;
        if previous.is_some_and(|value| value >= subtree.as_str()) {
            return Err(WireValidationError::NonCanonicalWorkspaceWritableSubtrees);
        }
        previous = Some(subtree);
    }
    for (index, subtree) in writable_subtrees.iter().enumerate() {
        if writable_subtrees[index + 1..]
            .iter()
            .any(|other| is_path_beneath(other, subtree) || is_path_beneath(subtree, other))
        {
            return Err(WireValidationError::OverlappingWorkspaceWritableSubtrees);
        }
    }
    Ok(())
}

fn is_path_beneath(path: &str, ancestor: &str) -> bool {
    path.strip_prefix(ancestor)
        .is_some_and(|suffix| suffix.starts_with('/'))
}

/// One operator-declared secret slot, named and placed by a start (ADR 0012).
///
/// A name and a number, and deliberately nothing else. There is no value here, no path and no
/// length, because the ledger frames the whole request (`canonical_request_hash_v2`): the only way
/// the material stays out of the hash is for it never to be in the request. Rotating what is behind
/// `slot` therefore changes no byte a client can read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretSlotRequest {
    /// The operator-declared slot name.
    pub slot: String,
    /// The descriptor the sealed `memfd` must arrive at inside the child.
    pub fd: u32,
}

/// A slot name: `[a-z][a-z0-9_]{0,63}`.
///
/// Non-secret by construction — it is the `memfd` name the child reads back through
/// `/proc/self/fd`, and it is what an error is allowed to say
/// (`docs/design/04-security-and-isolation.md:79`).
pub fn valid_secret_slot_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().enumerate().all(|(index, byte)| {
            if index == 0 {
                byte.is_ascii_lowercase()
            } else {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
            }
        })
}

/// Checks a start's named slots against every rule ADR 0012 names.
///
/// Whether the *name* is declared by this operator is the driver's question — this is the shape.
///
/// # Errors
///
/// Returns the rule that was broken. Nothing is adjusted: a slot that cannot be placed exactly
/// where it was asked for refuses the dispatch.
pub fn validate_secret_slots(slots: &[SecretSlotRequest]) -> Result<(), WireValidationError> {
    if slots.len() > MAX_SECRET_SLOTS as usize {
        return Err(WireValidationError::InvalidSecretSlotBounds);
    }
    let mut names: BTreeSet<&str> = BTreeSet::new();
    let mut descriptors: BTreeSet<u32> = BTreeSet::new();
    for slot in slots {
        if !valid_secret_slot_name(&slot.slot) {
            return Err(WireValidationError::InvalidSecretSlotName);
        }
        if !(MIN_SECRET_SLOT_FD..=MAX_SECRET_SLOT_FD).contains(&slot.fd) {
            return Err(WireValidationError::InvalidSecretSlotDescriptor);
        }
        if !names.insert(slot.slot.as_str()) {
            return Err(WireValidationError::DuplicateSecretSlotName);
        }
        if !descriptors.insert(slot.fd) {
            return Err(WireValidationError::DuplicateSecretSlotDescriptor);
        }
    }
    Ok(())
}

/// The `SUBSTRATE_SECRET_SLOTS` value for a start: `name=fd`, comma-separated, sorted by name.
///
/// `None` when no slot is named, so the variable is absent rather than empty — an empty mapping and
/// no mapping are different claims and a child should not have to tell them apart.
pub fn secret_slot_environment(slots: &[SecretSlotRequest]) -> Option<String> {
    if slots.is_empty() {
        return None;
    }
    let sorted: BTreeMap<&str, u32> = slots
        .iter()
        .map(|slot| (slot.slot.as_str(), slot.fd))
        .collect();
    Some(
        sorted
            .into_iter()
            .map(|(name, fd)| format!("{name}={fd}"))
            .collect::<Vec<_>>()
            .join(","),
    )
}

/// One declared egress aperture as a capability fact: a name and the address it is pinned to.
///
/// Deployment vocabulary, published so `/v1/machine` can answer "what could this daemon ever
/// reach". `destination` is the resolved `address:port`, not the configured host string, because
/// the resolved one is what the kernel would actually be asked for
/// (`docs/design/04-security-and-isolation.md` § 4).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EgressApertureFact {
    pub name: String,
    pub destination: String,
    /// The declared byte ceiling, if this aperture carries one (ADR 0014).
    ///
    /// Published so `/v1/machine` answers "how much could this daemon ever pass" rather than only
    /// "where could it reach". Absent means unbounded, which is what every aperture was before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

/// An aperture name: `[a-z][a-z0-9_]{0,63}`, the same shape a secret slot name has.
///
/// Deliberately excludes `.` and `:`, so a destination can never be spelled as a name by accident
/// — `api.example.com:443` fails this and is then refused *by name* rather than reported as an
/// aperture nobody declared (design 10 § 5, row 3).
pub fn valid_aperture_name(name: &str) -> bool {
    valid_secret_slot_name(name)
}

/// Reads as a destination rather than a name: anything carrying a host separator or a port.
///
/// The successor input schema has no destination field at all, so a conforming client's raw
/// destination is `schema-invalid` first. This exists for the one case the schema cannot see: a
/// *name* that parses as `host:port`, which is a rejected escalation and not a configuration typo.
/// Reads as a declared byte ceiling: any term spelling `max=`, at any position, in any case.
///
/// A ceiling is deployment vocabulary and `ConfinementRequest` is `deny_unknown_fields`, so a
/// conforming client that adds a ceiling *field* is `schema-invalid` before this runs. This exists
/// for the one shape the schema cannot see — a ceiling smuggled into the name — and it is checked
/// before [`reads_as_destination`], which would otherwise answer "destination" for the `/` in
/// `model/max=1MiB` and send an operator looking for the wrong escalation (ADR 0014).
///
/// **The comparison is on bytes, and it has to be.** `value` is whatever a client put in the
/// request; this and [`reads_as_destination`] run *before* [`valid_aperture_name`], because a name
/// that reads as an escalation must be refused as that escalation rather than as a name typo, and
/// that ordering is the whole point of both codes. So neither may assume the name is ASCII: a
/// `&str[..4]` here panics whenever byte index 4 lands inside a multi-byte character, turning a
/// `422` into a dropped connection — invariant 3 inverted. `get(..4)` on the bytes is total for
/// every input, including one shorter than the prefix.
fn reads_as_ceiling(value: &str) -> bool {
    value.split('/').any(|term| {
        term.len() > 4
            && term
                .as_bytes()
                .get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"max="))
    })
}

fn reads_as_destination(value: &str) -> bool {
    value.contains(':')
        || value.contains('/')
        || value.contains('.')
        || value.parse::<std::net::IpAddr>().is_ok()
}

/// Checks the aperture half of one sandbox request against every rule ADR 0013 names.
///
/// Shape only. Whether *this* deployment declared the name is the driver's question, and whether
/// the mechanism verified is the capability's; both are answered after this and neither here.
///
/// # Errors
///
/// Returns the rule that was broken. Nothing is adjusted: a start that cannot have the aperture it
/// named gets a refusal, never a quieter network.
pub fn validate_aperture_request(
    network: NetworkMode,
    aperture: Option<&str>,
) -> Result<(), WireValidationError> {
    match (network, aperture) {
        (NetworkMode::None, None) => Ok(()),
        (NetworkMode::None, Some(_)) | (NetworkMode::Aperture, None) => {
            Err(WireValidationError::ApertureModeMismatch)
        }
        (NetworkMode::Aperture, Some(name)) => {
            if reads_as_ceiling(name) {
                return Err(WireValidationError::ApertureCeilingInRequest);
            }
            if reads_as_destination(name) {
                return Err(WireValidationError::ApertureDestinationInRequest);
            }
            if !valid_aperture_name(name) {
                return Err(WireValidationError::InvalidApertureName);
            }
            Ok(())
        }
    }
}

/// Checks the whole aperture selection of one sandbox request: one `aperture`, or an `apertures`
/// list (design 26 § 2).
///
/// An empty list is the single-aperture request and keeps exactly the rules of
/// [`validate_aperture_request`]. A list is checked in this order: it cannot be combined with
/// `aperture` and needs `network: "aperture"` ([`WireValidationError::ApertureModeMismatch`]),
/// then its length ([`WireValidationError::AperturesTooFew`] under two,
/// [`WireValidationError::AperturesTooMany`] over [`MAX_EGRESS_APERTURES`]), then each name in
/// order: the per-name rules a single `aperture` has, and then whether an earlier element already
/// named it ([`WireValidationError::ApertureListedTwice`]). Shape only, as for one aperture:
/// whether the deployment declared each name is the driver's question.
///
/// # Errors
///
/// Returns the first rule broken. Nothing is adjusted: a list is never shortened, deduplicated or
/// reordered to make it admissible.
pub fn validate_aperture_selection(
    sandbox: &ConfinementRequest,
) -> Result<(), WireValidationError> {
    if sandbox.apertures.is_empty() {
        return validate_aperture_request(sandbox.network, sandbox.aperture.as_deref());
    }
    if sandbox.aperture.is_some() || sandbox.network != NetworkMode::Aperture {
        return Err(WireValidationError::ApertureModeMismatch);
    }
    if sandbox.apertures.len() < 2 {
        return Err(WireValidationError::AperturesTooFew);
    }
    if sandbox.apertures.len() > MAX_EGRESS_APERTURES as usize {
        return Err(WireValidationError::AperturesTooMany);
    }
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for name in &sandbox.apertures {
        validate_aperture_request(NetworkMode::Aperture, Some(name))?;
        if !seen.insert(name.as_str()) {
            return Err(WireValidationError::ApertureListedTwice);
        }
    }
    Ok(())
}

/// Checks the working directory a start names (design 26 § 1).
///
/// Absent is `/workspace` and always admitted. A named directory must be absolute and lexically
/// normal: it begins with `/`, has no empty, `.` or `..` component, no trailing `/` and no NUL,
/// and is at most [`MAX_WORKDIR_BYTES`] bytes. Then it must be at or beneath a mount this start
/// places: `/workspace`, the `mount` of one of its `read_only_roots` or `writable_roots`
/// (ADR 0038 decision 7), `/scratch` when it asks for scratch, or `/runtime` when it carries a
/// capsule. Whether the directory exists in the sandbox is
/// the driver's question, answered with [`EXEC_WORKDIR_MISSING`] after the mounts are placed.
///
/// # Errors
///
/// [`WireValidationError::WorkdirInvalid`] for a path that is not absolute, normal and within its
/// bound, checked first; [`WireValidationError::WorkdirOutsideMounts`] for a normal path no placed
/// mount contains.
pub fn validate_workdir(input: &ExecStartInput) -> Result<(), WireValidationError> {
    let Some(workdir) = input.workdir.as_deref() else {
        return Ok(());
    };
    if !lexically_normal_absolute(workdir) {
        return Err(WireValidationError::WorkdirInvalid);
    }
    let at_or_beneath = |mount: &str| workdir == mount || is_path_beneath(workdir, mount);
    let placed = at_or_beneath(EXEC_WORKSPACE_MOUNT)
        || input
            .read_only_roots
            .iter()
            .any(|root| at_or_beneath(&root.mount))
        || input
            .writable_roots
            .iter()
            .any(|root| at_or_beneath(root.mount()))
        || (input.scratch.is_some() && at_or_beneath(EXEC_SCRATCH_MOUNT))
        || (input.capsule.is_some() && at_or_beneath(EXECUTION_CAPSULE_MOUNT));
    if placed {
        Ok(())
    } else {
        Err(WireValidationError::WorkdirOutsideMounts)
    }
}

fn lexically_normal_absolute(path: &str) -> bool {
    if path.len() > MAX_WORKDIR_BYTES || path.contains('\0') {
        return false;
    }
    if path == "/" {
        return true;
    }
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    rest.split('/')
        .all(|component| !matches!(component, "" | "." | ".."))
}

/// One named start refusal a design states with its status and class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecStartRefusal {
    /// The `error.code`.
    pub code: &'static str,
    /// The HTTP status the daemon answers with.
    pub status: u16,
    /// The `error.class`.
    pub class: ErrorClass,
    /// The `error.message`: it names the rule and never echoes the request's path or names.
    pub message: &'static str,
}

/// The four working-directory refusals of design 26 § 1, in the design's order.
pub const WORKDIR_REFUSALS: [ExecStartRefusal; 4] = [
    ExecStartRefusal {
        code: EXEC_WORKDIR_INVALID,
        status: 422,
        class: ErrorClass::Refused,
        message: "The working directory must be an absolute, lexically normal path of at most 4096 bytes.",
    },
    ExecStartRefusal {
        code: EXEC_WORKDIR_OUTSIDE_MOUNTS,
        status: 422,
        class: ErrorClass::Refused,
        message: "The working directory must be at or beneath /workspace, a declared read-only root mount, /scratch when scratch is requested, or /runtime when a capsule is carried.",
    },
    ExecStartRefusal {
        code: EXEC_WORKDIR_MISSING,
        status: 422,
        class: ErrorClass::Refused,
        message: "The working directory is not a directory reached without a symlink in the sandbox.",
    },
    ExecStartRefusal {
        code: EXEC_WORKDIR_UNSERVED,
        status: 501,
        class: ErrorClass::Unserved,
        message: "A working directory is not served by this host.",
    },
];

/// The four aperture-list refusals of design 26 § 2, in the design's order.
///
/// The first three are lexical and [`validate_aperture_selection`] decides them. The fourth needs
/// the operator's declared hosts, which no published fact carries, so only the driver decides it.
pub const APERTURE_LIST_REFUSALS: [ExecStartRefusal; 4] = [
    ExecStartRefusal {
        code: EXEC_APERTURES_TOO_FEW,
        status: 422,
        class: ErrorClass::Refused,
        message: "An aperture list names at least two apertures; one aperture is selected with aperture.",
    },
    ExecStartRefusal {
        code: EXEC_APERTURES_TOO_MANY,
        status: 422,
        class: ErrorClass::Refused,
        message: "An aperture list names at most 8 apertures.",
    },
    ExecStartRefusal {
        code: EXEC_APERTURE_LISTED_TWICE,
        status: 422,
        class: ErrorClass::Refused,
        message: "An aperture list names each aperture once.",
    },
    ExecStartRefusal {
        code: EXEC_APERTURE_HOST_LISTED_TWICE,
        status: 422,
        class: ErrorClass::Refused,
        message: "Each aperture in a list declares a distinct host name, and only the first may declare localhost; two for one name cannot both be reached.",
    },
];

/// The three local-endpoint refusals of ADR 0054 decision 9, in its order. Like every row of
/// [`exec_start_refusal`], a message names neither the endpoint nor the key.
pub const LOCAL_ENDPOINT_REFUSALS: [ExecStartRefusal; 3] = [
    ExecStartRefusal {
        code: EXEC_LOCAL_ENDPOINTS_UNSERVED,
        status: 501,
        class: ErrorClass::Unserved,
        message: "A selected local endpoint is not served by this host: its mechanism was not proved.",
    },
    ExecStartRefusal {
        code: EXEC_LOCAL_ENDPOINT_KEY_WITHOUT_ENDPOINT,
        status: 422,
        class: ErrorClass::Refused,
        message: "A local endpoint key is named only beside a selected local endpoint.",
    },
    ExecStartRefusal {
        code: EXEC_LOCAL_ENDPOINT_KEY_IN_USE,
        status: 409,
        class: ErrorClass::Conflict,
        message: "The local endpoint key is held by another live run on the same local endpoint.",
    },
];

/// A local endpoint key: 1 to [`MAX_LOCAL_ENDPOINT_KEY_BYTES`] bytes matching
/// `^[a-z0-9][a-z0-9-]*$` (ADR 0054 decision 3).
///
/// No `.` and no `/`, so a key names one entry of the declared directory and nothing above or
/// beneath it; no `_`, so a key is never a run id, every one of which holds one.
#[must_use]
pub fn valid_local_endpoint_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_LOCAL_ENDPOINT_KEY_BYTES
        && key.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || (index > 0 && byte == b'-')
        })
}

/// The `destination` a local endpoint declared on `port` publishes (ADR 0054 decision 7).
#[must_use]
pub fn local_endpoint_destination(port: u16) -> String {
    format!("{LOCAL_ENDPOINT_DESTINATION_PREFIX}{port}")
}

/// The eight writable-root refusals of ADR 0038: six lexical (422), then the two unserved kinds
/// (501).
///
/// The two unserved messages are templates: `{name}` stands for the host root name or the
/// workspace id the start named, which [`writable_root_refusal`] fills in. The lexical messages
/// name the rule and never echo the request.
pub const WRITABLE_ROOT_REFUSALS: [ExecStartRefusal; 8] = [
    ExecStartRefusal {
        code: EXEC_WRITABLE_ROOTS_EXCEEDED,
        status: 422,
        class: ErrorClass::Refused,
        message: "A start declares at most 8 writable roots.",
    },
    ExecStartRefusal {
        code: EXEC_WRITABLE_ROOT_NAME_INVALID,
        status: 422,
        class: ErrorClass::Refused,
        message: "A writable root names a host root by a root name, or a Git checkout by a workspace id.",
    },
    ExecStartRefusal {
        code: EXEC_WRITABLE_ROOT_MOUNT_INVALID,
        status: 422,
        class: ErrorClass::Refused,
        message: "A writable root mount must be an absolute, canonical path other than /, of at most 4000 bytes.",
    },
    ExecStartRefusal {
        code: EXEC_WRITABLE_ROOT_MOUNT_RESERVED,
        status: 422,
        class: ErrorClass::Refused,
        message: "A writable root mount must not be, lie beneath or contain /usr, /bin, /lib, /lib64, /proc, /dev, /tmp, /etc, /workspace, /runtime or /scratch.",
    },
    ExecStartRefusal {
        code: EXEC_WRITABLE_ROOT_MOUNT_DUPLICATE,
        status: 422,
        class: ErrorClass::Refused,
        message: "Two writable roots name the same mount.",
    },
    ExecStartRefusal {
        code: EXEC_WRITABLE_ROOT_MOUNT_OVERLAP,
        status: 422,
        class: ErrorClass::Refused,
        message: "A writable root mount must not contain or lie beneath another writable root, and must not equal, contain or lie beneath a read-only root or file.",
    },
    ExecStartRefusal {
        code: EXEC_WRITABLE_ROOTS_HOST_UNSERVED,
        status: 501,
        class: ErrorClass::Unserved,
        message: "Writable host root {name} is not served by this host.",
    },
    ExecStartRefusal {
        code: EXEC_WRITABLE_ROOTS_GIT_UNSERVED,
        status: 501,
        class: ErrorClass::Unserved,
        message: "Writable Git root {name} is not served by this host.",
    },
];

/// Whether `id` is a workspace id: `ws_` and one or more ASCII alphanumerics, the published
/// `workspace-id` pattern.
fn is_workspace_id(id: &str) -> bool {
    id.strip_prefix("ws_")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Checks a start's writable roots against every lexical rule ADR 0038 names.
///
/// In order: the bound, then per entry its name, its mount's form, the reserved paths, the
/// read-only mounts of the same start; then the writable mounts against each other. Whether a host
/// name is declared, or a workspace is a Ready Git checkout of the caller, is not lexical.
///
/// # Errors
///
/// Returns the first rule that was broken; [`writable_root_refusal`] names its code. Nothing is
/// adjusted.
pub fn validate_writable_roots(input: &ExecStartInput) -> Result<(), WireValidationError> {
    let roots = &input.writable_roots;
    if roots.len() > MAX_WRITABLE_ROOTS as usize {
        return Err(WireValidationError::WritableRootsExceeded);
    }
    let nested = |a: &str, b: &str| a == b || is_path_beneath(a, b) || is_path_beneath(b, a);
    for root in roots {
        let named = match root {
            WritableRoot::Host(root) => is_root_name(&root.host),
            WritableRoot::Git(root) => is_workspace_id(&root.workspace),
        };
        if !named {
            return Err(WireValidationError::WritableRootNameInvalid);
        }
        let mount = root.mount();
        if !is_bounded_file_path(mount) || mount.len() > MAX_WRITABLE_ROOT_MOUNT_BYTES {
            return Err(WireValidationError::WritableRootMountInvalid);
        }
        if collides_with_owned_mount(mount)
            || WRITABLE_ROOT_RESERVED_MOUNTS
                .iter()
                .any(|reserved| mount == *reserved || (*reserved != "/" && nested(mount, reserved)))
        {
            return Err(WireValidationError::WritableRootMountReserved);
        }
        if input
            .read_only_roots
            .iter()
            .map(|root| root.mount.as_str())
            .chain(input.read_only_files.iter().map(|file| file.mount.as_str()))
            .any(|other| nested(mount, other))
        {
            return Err(WireValidationError::WritableRootMountOverlap);
        }
    }
    for (index, root) in roots.iter().enumerate() {
        for other in &roots[..index] {
            if root.mount() == other.mount() {
                return Err(WireValidationError::WritableRootMountDuplicate);
            }
            if nested(root.mount(), other.mount()) {
                return Err(WireValidationError::WritableRootMountOverlap);
            }
        }
    }
    Ok(())
}

/// Admits a start's writable roots against the published facts (ADR 0038 decision 5): every
/// lexical rule first ([`validate_writable_roots`]), then each entry in order against the fact of
/// its kind. A host root whose name the host fact does not list, or a Git root while the Git fact
/// is not `true`, is unserved with that name; nothing is skipped.
///
/// # Errors
///
/// The lexical rule that was broken, or the first entry no fact serves.
pub fn admit_writable_roots(
    input: &ExecStartInput,
    facts: &CapabilityFacts,
) -> Result<(), WireValidationError> {
    validate_writable_roots(input)?;
    for root in &input.writable_roots {
        match root {
            WritableRoot::Host(root) => {
                let declared = facts
                    .exec_writable_roots_host
                    .as_ref()
                    .is_some_and(|names| names.contains(&root.host));
                if !declared {
                    return Err(WireValidationError::WritableRootHostUnserved {
                        name: root.host.clone(),
                    });
                }
            }
            WritableRoot::Git(root) => {
                if facts.exec_writable_roots_git != Some(true) {
                    return Err(WireValidationError::WritableRootGitUnserved {
                        workspace: root.workspace.clone(),
                    });
                }
            }
        }
    }
    Ok(())
}

/// The ADR 0038 refusal a validation error names, with its message rendered: the unserved
/// templates carry the host root name or workspace id. `None` for every other error.
#[must_use]
pub fn writable_root_refusal(error: &WireValidationError) -> Option<(ExecStartRefusal, String)> {
    let (index, name) = match error {
        WireValidationError::WritableRootsExceeded => (0, None),
        WireValidationError::WritableRootNameInvalid => (1, None),
        WireValidationError::WritableRootMountInvalid => (2, None),
        WireValidationError::WritableRootMountReserved => (3, None),
        WireValidationError::WritableRootMountDuplicate => (4, None),
        WireValidationError::WritableRootMountOverlap => (5, None),
        WireValidationError::WritableRootHostUnserved { name } => (6, Some(name.as_str())),
        WireValidationError::WritableRootGitUnserved { workspace } => (7, Some(workspace.as_str())),
        _ => return None,
    };
    let refusal = WRITABLE_ROOT_REFUSALS[index];
    let message = match name {
        Some(name) => refusal.message.replace("{name}", name),
        None => refusal.message.to_owned(),
    };
    Some((refusal, message))
}

/// Looks up one of the design 26, ADR 0038 or ADR 0054 start refusals by its code; a message with
/// `{name}` is returned as a template.
pub fn exec_start_refusal(code: &str) -> Option<ExecStartRefusal> {
    WORKDIR_REFUSALS
        .iter()
        .chain(APERTURE_LIST_REFUSALS.iter())
        .chain(WRITABLE_ROOT_REFUSALS.iter())
        .chain(LOCAL_ENDPOINT_REFUSALS.iter())
        .find(|refusal| refusal.code == code)
        .copied()
}

/// The design 26 start refusal a validation error names, if it is one of them.
///
/// `None` for every other error, the per-name aperture errors included: those keep the codes
/// ADR 0013 and ADR 0014 gave them, whether the name came alone or in a list.
pub fn exec_start_refusal_for(error: &WireValidationError) -> Option<ExecStartRefusal> {
    let code = match error {
        WireValidationError::WorkdirInvalid => EXEC_WORKDIR_INVALID,
        WireValidationError::WorkdirOutsideMounts => EXEC_WORKDIR_OUTSIDE_MOUNTS,
        WireValidationError::AperturesTooFew => EXEC_APERTURES_TOO_FEW,
        WireValidationError::AperturesTooMany => EXEC_APERTURES_TOO_MANY,
        WireValidationError::ApertureListedTwice => EXEC_APERTURE_LISTED_TWICE,
        _ => return None,
    };
    exec_start_refusal(code)
}

/// Validates the initial window a session start declares against the mode it declared.
///
/// A `pty` start states its window and a `pipes` start states none: substrate has nothing to
/// observe about a client's terminal, the client does, and inventing 80x24 would be manufacturing a
/// fact (design 13). The same bounds decide a `resize` frame, so a window admitted at start and a
/// window admitted mid-session are the same rule read from one place.
///
/// # Errors
///
/// Returns [`WireValidationError::InvalidSessionWindow`] when a `pty` start carries no window, a
/// `pipes` start carries one, or either axis is outside 1..=1000 cells.
pub fn validate_session_window(
    mode: SessionMode,
    window: Option<&PtyWindow>,
) -> Result<(), WireValidationError> {
    match (mode, window) {
        (SessionMode::Pipes, None) => Ok(()),
        (SessionMode::Pipes, Some(_)) | (SessionMode::Pty, None) => {
            Err(WireValidationError::InvalidSessionWindow)
        }
        (SessionMode::Pty, Some(window)) => {
            if window.within_bounds() {
                Ok(())
            } else {
                Err(WireValidationError::InvalidSessionWindow)
            }
        }
    }
}

/// An absolute path with no `.`, no `..`, no empty component and no trailing slash.
///
/// Canonical in the textual sense only. Whether the host path exists and is a directory is the
/// driver's question, because only it can answer without racing.
fn is_absolute_canonical(path: &str) -> bool {
    // A NUL ends the string the kernel sees, so a path carrying one names a different path than the
    // one admitted; the published `host-absolute-path` pattern excludes it as well.
    if !path.starts_with('/')
        || path.len() > 1 && path.ends_with('/')
        || path.contains("//")
        || path.contains('\0')
    {
        return false;
    }
    let components: Vec<&str> = path
        .split('/')
        .skip(1)
        .filter(|part| !part.is_empty())
        .collect();
    !components.is_empty()
        && components.len() <= MAX_PATH_DEPTH
        && components.iter().all(|part| *part != "." && *part != "..")
}

/// [`is_absolute_canonical`], within the byte bounds the `0.18.0` `host-absolute-path` definition
/// publishes for a declared read-only file (ADR 0033): the whole path and every component.
fn is_bounded_file_path(path: &str) -> bool {
    is_absolute_canonical(path)
        && path.len() <= MAX_READ_ONLY_FILE_PATH_BYTES
        && path
            .split('/')
            .all(|part| part.len() <= MAX_READ_ONLY_FILE_COMPONENT_BYTES)
}

/// Validates all capsule bytes and returns the exact admitted size observation.
///
/// # Errors
///
/// Returns a typed validation error when any manifest or byte invariant is false.
pub fn validate_execution_capsule(
    capsule: &ExecutionCapsuleInput,
) -> Result<ExecutionCapsuleValidation, WireValidationError> {
    if !is_canonical_sha256(&capsule.manifest_sha256) {
        return Err(WireValidationError::InvalidCapsuleDigest);
    }
    let computed = canonical_execution_capsule_hash(&capsule.entrypoint, &capsule.files)?;
    if computed != capsule.manifest_sha256 {
        return Err(WireValidationError::CapsuleManifestMismatch);
    }
    let mut total_bytes = 0_u64;
    for file in &capsule.files {
        let bytes = file.content.decode()?;
        let size =
            u64::try_from(bytes.len()).map_err(|_| WireValidationError::InvalidCapsuleBounds)?;
        if size > MAX_EXECUTION_CAPSULE_FILE_BYTES {
            return Err(WireValidationError::InvalidCapsuleBounds);
        }
        total_bytes = total_bytes
            .checked_add(size)
            .filter(|value| *value <= MAX_EXECUTION_CAPSULE_BYTES)
            .ok_or(WireValidationError::InvalidCapsuleBounds)?;
        if hex::encode(Sha256::digest(&bytes)) != file.sha256 {
            return Err(WireValidationError::CapsuleContentMismatch);
        }
    }
    Ok(ExecutionCapsuleValidation {
        file_count: u32::try_from(capsule.files.len())
            .map_err(|_| WireValidationError::InvalidCapsuleBounds)?,
        total_bytes,
    })
}

fn is_canonical_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// Computes the exact phase-2 request digest over the canonical length-delimited tuple.
///
/// # Errors
///
/// Returns a [`WireValidationError`] when the input cannot be represented by the pinned format.
pub fn canonical_request_hash(
    method: &str,
    normalized_address: &str,
    input: &Value,
) -> Result<String, WireValidationError> {
    let canonical = canonical_json(input)?;
    let fields = [
        b"1".as_slice(),
        method.as_bytes(),
        normalized_address.as_bytes(),
        canonical.as_bytes(),
    ];
    let mut framed = Vec::new();
    for field in fields {
        let length =
            u32::try_from(field.len()).map_err(|_| WireValidationError::UnsupportedNumber)?;
        framed.extend_from_slice(&length.to_be_bytes());
        framed.extend_from_slice(field);
    }
    Ok(hex::encode(Sha256::digest(&framed)))
}

/// Computes the phase-3 request digest from the caller's raw JSON input value and query.
///
/// Valid form queries are percent-decoded strictly and represented as a sorted multiset of
/// key/value pairs. Sorting makes pair order irrelevant while preserving duplicates. A malformed
/// percent escape or non-UTF-8 decoded component is represented in a separate `raw` domain using
/// the exact query bytes, so even a bindable query-shape refusal has a deterministic identity.
///
/// # Errors
///
/// Returns a [`WireValidationError`] when a field cannot be represented by the pinned framing.
pub fn canonical_request_hash_v2(
    method: &str,
    normalized_address: &str,
    raw_input: &Value,
    raw_query: Option<&str>,
) -> Result<String, WireValidationError> {
    let canonical_input = canonical_json(raw_input).unwrap_or_else(|_| {
        format!(
            "rejected-number-json:{}",
            deterministic_structural_json(raw_input)
        )
    });
    let canonical_query = canonical_query(raw_query.unwrap_or(""))?;
    let fields = [
        b"2".as_slice(),
        method.as_bytes(),
        normalized_address.as_bytes(),
        canonical_input.as_bytes(),
        canonical_query.as_bytes(),
    ];
    let mut framed = Vec::new();
    for field in fields {
        append_framed(&mut framed, field)?;
    }
    Ok(hex::encode(Sha256::digest(&framed)))
}

fn deterministic_structural_json(value: &Value) -> String {
    fn render(value: &Value, output: &mut String) {
        match value {
            Value::Null => output.push_str("null"),
            Value::Bool(value) => output.push_str(if *value { "true" } else { "false" }),
            Value::Number(number) => output.push_str(&number.to_string()),
            Value::String(value) => {
                output.push_str(&serde_json::to_string(value).expect("string serialization"));
            }
            Value::Array(items) => {
                output.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index != 0 {
                        output.push(',');
                    }
                    render(item, output);
                }
                output.push(']');
            }
            Value::Object(entries) => {
                let mut entries = entries.iter().collect::<Vec<_>>();
                entries
                    .sort_by(|(left, _), (right, _)| left.encode_utf16().cmp(right.encode_utf16()));
                output.push('{');
                for (index, (key, item)) in entries.into_iter().enumerate() {
                    if index != 0 {
                        output.push(',');
                    }
                    output.push_str(&serde_json::to_string(key).expect("key serialization"));
                    output.push(':');
                    render(item, output);
                }
                output.push('}');
            }
        }
    }
    let mut output = String::new();
    render(value, &mut output);
    output
}

/// Returns the exact phase-3 canonical representation of a raw form query.
///
/// # Errors
///
/// Returns [`WireValidationError::UnsupportedNumber`] if the bounded framing cannot represent a
/// component count or component length.
pub fn canonical_query(raw_query: &str) -> Result<String, WireValidationError> {
    let mut pairs = Vec::new();
    let mut valid = true;
    if !raw_query.is_empty() {
        for pair in raw_query.as_bytes().split(|byte| *byte == b'&') {
            let separator = pair.iter().position(|byte| *byte == b'=');
            let (key, value) = separator.map_or((pair, b"".as_slice()), |index| {
                (&pair[..index], &pair[index + 1..])
            });
            let Some(key) = decode_query_component(key) else {
                valid = false;
                break;
            };
            let Some(value) = decode_query_component(value) else {
                valid = false;
                break;
            };
            pairs.push((key, value));
        }
    }
    if !valid {
        return Ok(format!(
            "malformed-raw\0{}",
            hex::encode(raw_query.as_bytes())
        ));
    }
    pairs.sort_by(|left, right| {
        left.0
            .as_bytes()
            .cmp(right.0.as_bytes())
            .then_with(|| left.1.as_bytes().cmp(right.1.as_bytes()))
    });
    let pairs = pairs
        .into_iter()
        .map(|(key, value)| Value::Array(vec![Value::String(key), Value::String(value)]))
        .collect();
    Ok(format!("pairs\0{}", canonical_json(&Value::Array(pairs))?))
}

fn append_framed(output: &mut Vec<u8>, field: &[u8]) -> Result<(), WireValidationError> {
    let length = u32::try_from(field.len()).map_err(|_| WireValidationError::UnsupportedNumber)?;
    output.extend_from_slice(&length.to_be_bytes());
    output.extend_from_slice(field);
    Ok(())
}

fn decode_query_component(encoded: &[u8]) -> Option<String> {
    let mut decoded = Vec::with_capacity(encoded.len());
    let mut index = 0;
    while index < encoded.len() {
        match encoded[index] {
            b'+' => decoded.push(b' '),
            b'%' => {
                let high = *encoded.get(index + 1)?;
                let low = *encoded.get(index + 2)?;
                decoded.push(hex_nibble(high)? << 4 | hex_nibble(low)?);
                index += 2;
            }
            byte => decoded.push(byte),
        }
        index += 1;
    }
    String::from_utf8(decoded).ok()
}

const fn hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

/// Serializes JSON using the integer-only subset of RFC 8785 used by the contract bundle.
///
/// # Errors
///
/// Returns a [`WireValidationError`] for floating-point or unsupported JSON numbers.
pub fn canonical_json(value: &Value) -> Result<String, WireValidationError> {
    fn render(value: &Value, output: &mut String) -> Result<(), WireValidationError> {
        match value {
            Value::Null => output.push_str("null"),
            Value::Bool(true) => output.push_str("true"),
            Value::Bool(false) => output.push_str("false"),
            Value::Number(number) => {
                if number.is_f64() {
                    return Err(WireValidationError::FloatingPoint);
                }
                write!(output, "{number}").map_err(|_| WireValidationError::UnsupportedNumber)?;
            }
            Value::String(text) => output.push_str(
                &serde_json::to_string(text).map_err(|_| WireValidationError::UnsupportedNumber)?,
            ),
            Value::Array(items) => {
                output.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    render(item, output)?;
                }
                output.push(']');
            }
            Value::Object(entries) => {
                let mut entries = entries.iter().collect::<Vec<_>>();
                entries
                    .sort_by(|(left, _), (right, _)| left.encode_utf16().cmp(right.encode_utf16()));
                output.push('{');
                for (index, (key, item)) in entries.into_iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    output.push_str(
                        &serde_json::to_string(key)
                            .map_err(|_| WireValidationError::UnsupportedNumber)?,
                    );
                    output.push(':');
                    render(item, output)?;
                }
                output.push('}');
            }
        }
        Ok(())
    }

    let mut output = String::new();
    render(value, &mut output)?;
    Ok(output)
}

// The widest stored form of each result the operation ledger records, and the bounds of the
// members a request does not set (ADR 0053 decisions 6 and 7).
mod result_widths;
pub use result_widths::{
    MAX_APERTURE_DESTINATION_CHARS, MAX_APERTURE_LISTEN_CHARS, MAX_APERTURE_NAME_CHARS,
    MAX_APPLIED_CGROUP_CHARS, MAX_EXEC_REFUSAL_CODE_CHARS, MAX_EXEC_REFUSAL_MESSAGE_CHARS,
    MAX_EXEC_USAGE_CODE_CHARS, MAX_EXEC_USAGE_MESSAGE_CHARS, MAX_LABEL_KEY_CHARS,
    MAX_LABEL_VALUE_CHARS, MAX_LABELS, MAX_LEASE_ACTOR_CHARS, MAX_LEASE_PRINCIPAL_CHARS,
    MAX_OPERATION_ID_CHARS, MAX_PROCESS_EXIT_SIGNAL_CHARS, MAX_RESOURCE_ID_CHARS,
    MAX_TIMESTAMP_CHARS,
};

#[cfg(test)]
mod tests {
    use super::{
        ADVERTISED_CONTRACT_BUNDLE, ADVERTISED_CONTRACT_BUNDLE_SHA256, APERTURE_CA_BUNDLE_PATH,
        APERTURE_HOSTS_PATH, EXEC_SCRATCH_MOUNT, EXECUTION_CAPSULE_HASH_DOMAIN,
        EXECUTION_CAPSULE_MOUNT, MAX_PTY_WINDOW_COLUMNS, MAX_PTY_WINDOW_ROWS, MAX_READ_ONLY_ROOTS,
        ReadOnlyRoot, WireValidationError, WorkspaceAccess, validate_read_only_roots,
        validate_workspace_access,
    };
    use super::{
        Base64Content, Base64Encoding, ExecutionCapsuleFile, ExecutionCapsuleFileRole,
        ExecutionCapsuleInput, OutputStream, PipeClientFrame, PipeServerFrame,
        canonical_execution_capsule_hash, canonical_json, canonical_query, canonical_request_hash,
        canonical_request_hash_v2, validate_execution_capsule, validate_relative_path,
    };
    use super::{
        CapabilityFacts, PipeSessionStartInput, PtyWindow, SessionMode, validate_session_window,
    };
    use super::{SESSION_PROTOCOL_ERROR_CODES, SessionProtocolErrorCode};
    use serde::Deserialize as _;
    use serde_json::Value;
    use sha2::{Digest as _, Sha256};

    #[derive(serde::Deserialize)]
    struct HashFixtures {
        cases: Vec<HashCase>,
    }

    #[derive(serde::Deserialize)]
    struct HashCase {
        input: Value,
        jcs_input_hex: String,
        method: String,
        normalized_address: String,
        sha256: String,
    }

    #[derive(serde::Deserialize)]
    struct HashFixturesV2 {
        cases: Vec<HashCaseV2>,
    }

    #[derive(serde::Deserialize)]
    struct HashCaseV2 {
        canonical_input_hex: String,
        canonical_query_hex: String,
        input_mode: String,
        method: String,
        normalized_address: String,
        raw_input: Value,
        raw_query: EncodedBytes,
        sha256: String,
        tuple_hex: String,
    }

    #[derive(serde::Deserialize)]
    struct EncodedBytes {
        data: String,
        encoding: String,
    }

    fn assert_hash_fixtures(fixture: &str) {
        let fixtures = HashFixtures::deserialize(&mut serde_json::Deserializer::from_str(fixture))
            .expect("fixture parses");
        for case in fixtures.cases {
            assert_eq!(
                hex::encode(canonical_json(&case.input).expect("input canonicalizes")),
                case.jcs_input_hex
            );
            assert_eq!(
                canonical_request_hash(&case.method, &case.normalized_address, &case.input)
                    .expect("request hashes"),
                case.sha256
            );
        }
    }

    #[test]
    fn exact_phase_2_bundle_hash_fixtures_match() {
        assert_hash_fixtures(include_str!(
            "../../../contracts/substrate-wire/0.1.0/fixtures/canonical-hash.json"
        ));
    }

    #[test]
    fn exact_phase_3_bundle_hash_fixtures_match() {
        let fixture =
            include_str!("../../../contracts/substrate-wire/0.2.0/fixtures/canonical-hash.json");
        let fixtures =
            HashFixturesV2::deserialize(&mut serde_json::Deserializer::from_str(fixture))
                .expect("fixture parses");
        for case in fixtures.cases {
            assert_eq!(case.raw_query.encoding, "hex");
            let query_bytes = hex::decode(&case.raw_query.data).expect("query hex decodes");
            let raw_query = std::str::from_utf8(&query_bytes).expect("HTTP query is UTF-8");
            let canonical_input = match case.input_mode.as_str() {
                "rfc8785-jcs" => canonical_json(&case.raw_input).expect("input canonicalizes"),
                "rejected-number-json" => format!(
                    "rejected-number-json:{}",
                    super::deterministic_structural_json(&case.raw_input)
                ),
                mode => panic!("unknown fixture input mode {mode}"),
            };
            let query = canonical_query(raw_query).expect("query canonicalizes");
            assert_eq!(
                hex::encode(canonical_input.as_bytes()),
                case.canonical_input_hex
            );
            assert_eq!(hex::encode(query.as_bytes()), case.canonical_query_hex);

            let fields = [
                b"2".as_slice(),
                case.method.as_bytes(),
                case.normalized_address.as_bytes(),
                canonical_input.as_bytes(),
                query.as_bytes(),
            ];
            let mut tuple = Vec::new();
            for field in fields {
                tuple.extend_from_slice(
                    &u32::try_from(field.len())
                        .expect("fixture field length fits u32")
                        .to_be_bytes(),
                );
                tuple.extend_from_slice(field);
            }
            assert_eq!(hex::encode(&tuple), case.tuple_hex);
            assert_eq!(
                canonical_request_hash_v2(
                    &case.method,
                    &case.normalized_address,
                    &case.raw_input,
                    Some(raw_query),
                )
                .expect("request hashes"),
                case.sha256
            );
        }
    }

    #[test]
    fn execution_capsule_hash_binds_order_metadata_and_bytes() {
        let bytes = b"#!/bin/sh\nprintf capsule";
        let mut files = vec![ExecutionCapsuleFile {
            path: "bin/harness".to_owned(),
            role: ExecutionCapsuleFileRole::Runtime,
            executable: true,
            sha256: hex::encode(Sha256::digest(bytes)),
            content: Base64Content {
                encoding: Base64Encoding::Base64,
                data: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes),
            },
        }];
        let digest = canonical_execution_capsule_hash("bin/harness", &files).expect("hashes");
        let capsule = ExecutionCapsuleInput {
            manifest_sha256: digest.clone(),
            entrypoint: "bin/harness".to_owned(),
            files: files.clone(),
        };
        let observed = validate_execution_capsule(&capsule).expect("capsule validates");
        assert_eq!(observed.file_count, 1);
        assert_eq!(observed.total_bytes, u64::try_from(bytes.len()).unwrap());

        files[0].content.data = "dGFtcGVyZWQ=".to_owned();
        let tampered = ExecutionCapsuleInput {
            manifest_sha256: digest,
            entrypoint: "bin/harness".to_owned(),
            files,
        };
        assert!(validate_execution_capsule(&tampered).is_err());
    }

    #[test]
    fn phase_3_query_binding_is_order_independent_but_duplicate_sensitive() {
        let input = serde_json::json!({"path": "a"});
        let left = canonical_request_hash_v2("POST", "/v1/x", &input, Some("b=2&a=1&a=1"))
            .expect("hashes");
        let reordered = canonical_request_hash_v2("POST", "/v1/x", &input, Some("a=1&b=2&a=1"))
            .expect("hashes");
        let one_duplicate =
            canonical_request_hash_v2("POST", "/v1/x", &input, Some("a=1&b=2")).expect("hashes");
        assert_eq!(left, reordered);
        assert_ne!(left, one_duplicate);
        assert_eq!(
            canonical_query("space=a+b&escaped=a%20b").expect("canonical query"),
            canonical_query("escaped=a+b&space=a%20b").expect("canonical query")
        );
    }

    #[test]
    fn malformed_query_binding_preserves_exact_raw_bytes_in_a_separate_domain() {
        assert_eq!(
            canonical_query("a=%zz").expect("raw query domain"),
            "malformed-raw\0".to_owned() + "613d257a7a"
        );
        assert_ne!(
            canonical_query("a=%zz").expect("raw query domain"),
            canonical_query("a=%ZZ").expect("raw query domain")
        );
        assert!(
            canonical_query("a=%FF")
                .expect("raw query domain")
                .starts_with("malformed-raw\0")
        );
    }

    #[test]
    fn rejected_number_input_is_still_deterministically_bound() {
        let left = serde_json::json!({"limit": 1.5, "nested": {"a": 1}});
        let reordered: Value =
            serde_json::from_str(r#"{"nested":{"a":1},"limit":1.5}"#).expect("raw input");
        assert_eq!(
            canonical_request_hash_v2("POST", "/v1/x", &left, None).expect("fallback hash"),
            canonical_request_hash_v2("POST", "/v1/x", &reordered, None).expect("fallback hash")
        );
        assert_ne!(
            canonical_request_hash_v2("POST", "/v1/x", &left, None).expect("fallback hash"),
            canonical_request_hash_v2(
                "POST",
                "/v1/x",
                &serde_json::json!({"limit": 1.6, "nested": {"a": 1}}),
                None,
            )
            .expect("fallback hash")
        );
    }

    #[test]
    fn relative_path_is_closed_and_depth_bounded() {
        assert!(validate_relative_path("src/main.rs").is_ok());
        for invalid in ["", "/etc/passwd", "../secret", "a//b", "a/./b", "a\\b"] {
            assert!(validate_relative_path(invalid).is_err(), "{invalid}");
        }
        assert!(validate_relative_path(&["a"; 65].join("/")).is_err());
    }

    #[test]
    fn a_directory_address_admits_exactly_the_root_dot_beside_every_relative_path() {
        // ADR 0052: `.` is the workspace's root on the directory page, and on no other address.
        assert!(super::validate_directory_address(super::WORKSPACE_ROOT_DIRECTORY).is_ok());
        assert_eq!(super::WORKSPACE_ROOT_DIRECTORY, ".");
        assert_eq!(
            validate_relative_path("."),
            Err(WireValidationError::InvalidPath),
            "the rule of every other file address still refuses `.`"
        );
        for path in ["src", "src/main.rs", ".hidden", "a.b", "..."] {
            assert_eq!(
                super::validate_directory_address(path),
                validate_relative_path(path),
                "{path}"
            );
            assert!(super::validate_directory_address(path).is_ok(), "{path}");
        }
        // `.` is the whole path or the path is refused, and the empty path stays refused.
        for invalid in [
            "", "..", "./a", "a/.", "./.", "a/..", "/", "/.", "./", ".\0", "a//b", "a\\b",
        ] {
            assert_eq!(
                super::validate_directory_address(invalid),
                Err(WireValidationError::InvalidPath),
                "{invalid:?}"
            );
        }
        assert_eq!(
            super::validate_directory_address(&["a"; 65].join("/")),
            Err(WireValidationError::InvalidPathDepth)
        );
    }

    #[test]
    fn raw_pipe_frames_are_closed_ordered_and_stream_attributed() {
        let output: PipeServerFrame = serde_json::from_value(serde_json::json!({
            "kind": "output",
            "sequence": 1,
            "stream": "stdout",
            "content": {"encoding": "base64", "data": "aGVsbG8="}
        }))
        .expect("selected frame decodes");
        assert!(matches!(
            output,
            PipeServerFrame::Output {
                sequence: 1,
                stream: OutputStream::Stdout,
                ..
            }
        ));
        assert!(
            serde_json::from_value::<PipeClientFrame>(serde_json::json!({
                "kind": "stdin",
                "sequence": 1,
                "content": {"encoding": "base64", "data": "eA=="},
                "future": true
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<PipeClientFrame>(serde_json::json!({
                "kind": "resize",
                "sequence": 1
            }))
            .is_err()
        );
    }

    /// Design 13: `SessionMode` grows, `SessionKind` does not, and an omitted `mode` can only ever
    /// mean `pipes` — the mechanical half of design 05 § 2's "a PTY is never substituted for
    /// pipes". A `0.4.0` client that never heard of a terminal cannot be handed one.
    #[test]
    fn an_omitted_session_mode_is_pipes_and_a_pty_start_carries_its_own_window() {
        let start: PipeSessionStartInput = serde_json::from_value(serde_json::json!({
            "exec": exec_start_value(),
            "input_limit_bytes": 65_536,
            "frame_limit_bytes": 4_096,
            "queued_frames": 4
        }))
        .expect("a start without a mode decodes");
        assert_eq!(start.mode, SessionMode::Pipes);
        assert_eq!(start.capture, super::CaptureMode::Recorded);
        assert!(
            serde_json::to_value(&start)
                .unwrap()
                .get("capture")
                .is_none()
        );
        let mut unrecorded = start.clone();
        unrecorded.capture = super::CaptureMode::Unrecorded;
        assert_eq!(
            serde_json::to_value(&unrecorded).unwrap()["capture"],
            "unrecorded"
        );
        assert_eq!(start.window, None);

        let pty: PipeSessionStartInput = serde_json::from_value(serde_json::json!({
            "exec": exec_start_value(),
            "input_limit_bytes": 65_536,
            "frame_limit_bytes": 4_096,
            "queued_frames": 4,
            "mode": "pty",
            "window": {"columns": 132, "rows": 40}
        }))
        .expect("a pty start decodes");
        assert_eq!(pty.mode, SessionMode::Pty);
        assert_eq!(
            pty.window,
            Some(PtyWindow {
                columns: 132,
                rows: 40
            })
        );
        assert_eq!(
            serde_json::to_value(SessionMode::Pty).expect("mode serialises"),
            serde_json::json!("pty")
        );
    }

    #[test]
    fn session_authority_transcript_is_framed_and_channel_bound() {
        let first = super::session_authority_transcript("sa_one", &[1; 32], 1_788_246_000_000);
        let same = super::session_authority_transcript("sa_one", &[1; 32], 1_788_246_000_000);
        let other_channel =
            super::session_authority_transcript("sa_one", &[2; 32], 1_788_246_000_000);
        let other_authority =
            super::session_authority_transcript("sa_two", &[1; 32], 1_788_246_000_000);
        assert_eq!(first, same);
        assert_ne!(first, other_channel);
        assert_ne!(first, other_authority);
        assert!(
            first
                .windows(super::SESSION_AUTHORITY_TRANSCRIPT_DOMAIN.len())
                .any(|window| window == super::SESSION_AUTHORITY_TRANSCRIPT_DOMAIN.as_bytes())
        );
    }

    /// Design 13: the client half of the pty vocabulary is `input`, `resize` and `signal`. The
    /// resize frame carries a window and nothing else, and a resize without one stays outside the
    /// closed vocabulary.
    #[test]
    fn the_resize_frame_carries_a_window_and_joins_the_closed_client_vocabulary() {
        let frame: PipeClientFrame = serde_json::from_value(serde_json::json!({
            "kind": "resize",
            "sequence": 3,
            "window": {"columns": 100, "rows": 30}
        }))
        .expect("a resize frame decodes");
        assert!(matches!(
            frame,
            PipeClientFrame::Resize {
                sequence: 3,
                window: PtyWindow {
                    columns: 100,
                    rows: 30
                }
            }
        ));
        assert!(
            serde_json::from_value::<PipeClientFrame>(serde_json::json!({
                "kind": "resize",
                "sequence": 3,
                "window": {"columns": 100, "rows": 30, "pixels": 4}
            }))
            .is_err(),
            "pixel dimensions are not on the wire"
        );
    }

    /// Design 13: 1–1000 cells on each axis, and **zero is refused rather than mapped to 80×24** —
    /// a zero dimension is how a terminal says *I do not know*, which is not what a client that
    /// sent a resize meant. A `pty` start without a window is refused for the same reason.
    #[test]
    fn a_window_is_one_to_one_thousand_cells_and_is_never_defaulted() {
        assert_eq!(MAX_PTY_WINDOW_COLUMNS, 1_000);
        assert_eq!(MAX_PTY_WINDOW_ROWS, 1_000);
        for (columns, rows) in [(1, 1), (80, 24), (1_000, 1_000)] {
            assert!(
                PtyWindow { columns, rows }.within_bounds(),
                "{columns}x{rows}"
            );
        }
        for (columns, rows) in [(0, 24), (80, 0), (0, 0), (1_001, 24), (80, 1_001)] {
            assert!(
                !PtyWindow { columns, rows }.within_bounds(),
                "{columns}x{rows}"
            );
        }
        let window = PtyWindow {
            columns: 80,
            rows: 24,
        };
        assert_eq!(
            validate_session_window(SessionMode::Pty, None),
            Err(WireValidationError::InvalidSessionWindow),
            "a pty start with no window is refused, never defaulted to 80x24"
        );
        assert_eq!(
            validate_session_window(SessionMode::Pipes, Some(&window)),
            Err(WireValidationError::InvalidSessionWindow),
            "a pipes start carrying a window is refused"
        );
        assert_eq!(
            validate_session_window(
                SessionMode::Pty,
                Some(&PtyWindow {
                    columns: 0,
                    rows: 24
                })
            ),
            Err(WireValidationError::InvalidSessionWindow)
        );
        assert_eq!(
            validate_session_window(SessionMode::Pty, Some(&window)),
            Ok(())
        );
        assert_eq!(validate_session_window(SessionMode::Pipes, None), Ok(()));
    }

    /// Invariant 4 and design 13: `sessions.pty` is a driver fact, absent by default, and carries
    /// its own wire name. Absent means every terminal request is refused by name; it never means
    /// "probably yes".
    #[test]
    fn the_sessions_pty_fact_is_absent_by_default_and_carries_its_wire_name() {
        let facts = CapabilityFacts::default();
        assert_eq!(facts.sessions_pty, None);
        let rendered = serde_json::to_value(&facts).expect("facts serialise");
        assert!(
            rendered.get("sessions.pty").is_none(),
            "an absent fact is absent from the document, not false"
        );
        let published = CapabilityFacts {
            sessions_pty: Some(true),
            ..CapabilityFacts::default()
        };
        assert_eq!(
            serde_json::to_value(&published).expect("facts serialise")["sessions.pty"],
            serde_json::json!(true)
        );
    }

    fn exec_start_value() -> Value {
        serde_json::json!({
            "workspace": "ws_test",
            "argv": ["/bin/sh"],
            "env": {"allow": [], "set": {}},
            "sandbox": {
                "capability_snapshot": format!("sha256:{}", "7".repeat(64)),
                "network": "none",
                "profile": "workspace",
                "require": true
            },
            "limits": {
                "timeout_ms": 5_000,
                "output_bytes": 65_536,
                "processes": 16,
                "memory_bytes": 67_108_864,
                "cpu_millis": 1_000
            },
            "wait": false,
            "read_only_roots": [],
            "secret_slots": [],
            "lease_ttl_ms": 60_000
        })
    }

    /// The class is closed by construction, and this proves the two halves of it agree.
    ///
    /// `SessionProtocolErrorCode::ALL` is what a caller enumerates and
    /// `SESSION_PROTOCOL_ERROR_CODES` is what the contract publishes. A variant added without a
    /// wire word, or a word added without a variant, fails here rather than shipping a code a
    /// client cannot look up — which is the defect this type exists to make unrepresentable.
    #[test]
    fn every_protocol_error_variant_has_a_wire_word_and_the_reverse() {
        let mut from_variants: Vec<&str> = SessionProtocolErrorCode::ALL
            .iter()
            .map(|member| member.as_str())
            .collect();
        from_variants.sort_unstable();
        let mut published: Vec<&str> = SESSION_PROTOCOL_ERROR_CODES.to_vec();
        published.sort_unstable();
        assert_eq!(from_variants, published);
        // Dedup *before* counting. Comparing `from_variants.len()` with `ALL.len()` was a
        // tautology — the first is built by mapping the second — so two variants sharing one wire
        // word passed it, and `check_pty_refusal_class` collects into a `BTreeSet`, which loses the
        // duplicate too. `classify` would then return whichever came first and the other variant
        // would be unreachable.
        let mut distinct = from_variants.clone();
        distinct.dedup();
        assert_eq!(
            distinct.len(),
            SessionProtocolErrorCode::ALL.len(),
            "two variants share one wire word: {from_variants:?}"
        );
        for member in SessionProtocolErrorCode::ALL {
            assert_eq!(SessionProtocolErrorCode::classify(member.as_str()), member);
            assert!(
                member.as_str().starts_with("session."),
                "{} is outside the published protocol-error code pattern",
                member.as_str()
            );
        }
        // Anything a driver can return that is not a member classifies rather than escaping.
        for outside in [
            "exec.cgroup-missing",
            "exec.observe-timeout",
            "exec.sandbox-unavailable",
            "resource.not-found",
        ] {
            assert_eq!(
                SessionProtocolErrorCode::classify(outside),
                SessionProtocolErrorCode::DriverRefused
            );
        }
    }

    /// Every integer a client may put on a channel frame reads the way the schema declares it.
    ///
    /// The enumeration is exhaustive over both channel-frame vocabularies' **client** branches:
    /// `sequence` on all four kinds, `grace_ms` on `signal`, and the window axes on `resize`. The
    /// remaining integers in those documents are on server frames, which substrate constructs and
    /// never reads a client's bytes into.
    ///
    /// Out of range is not the same as outside the vocabulary, and the two saturations differ on
    /// purpose: a window's declared minimum is 1 so `0` is out of range, and `grace_ms`'s is 0 so a
    /// negative has to saturate *up* to stay out of range rather than become a valid zero grace.
    #[test]
    fn every_client_frame_integer_reads_the_way_the_schema_declares_it() {
        use super::PtyWindow;

        let decode = |text: &str| serde_json::from_str::<PipeClientFrame>(text);
        // A zero fractional part is an integer to every conforming validator, on every field.
        assert!(matches!(
            decode(r#"{"kind":"resize","sequence":1.0,"window":{"columns":132.0,"rows":43.0}}"#)
                .expect("an admitted frame"),
            PipeClientFrame::Resize {
                sequence: 1,
                window: PtyWindow {
                    columns: 132,
                    rows: 43
                }
            }
        ));
        assert!(matches!(
            decode(r#"{"kind":"stdin","sequence":2.0,"content":{"encoding":"base64","data":""}}"#)
                .expect("an admitted frame"),
            PipeClientFrame::Stdin { sequence: 2, .. }
        ));
        assert!(matches!(
            decode(r#"{"kind":"close-input","sequence":3.0}"#).expect("an admitted frame"),
            PipeClientFrame::CloseInput { sequence: 3 }
        ));
        assert!(matches!(
            decode(r#"{"kind":"signal","sequence":4.0,"signal":"TERM","grace_ms":1000.0}"#)
                .expect("an admitted frame"),
            PipeClientFrame::Signal {
                sequence: 4,
                grace_ms: 1000,
                ..
            }
        ));

        // Out of range decodes and lands outside its own declared bound, so the field's published
        // refusal answers rather than "your frame is not a frame".
        for (text, sequence) in [
            (r#"{"kind":"close-input","sequence":-1}"#, 0),
            (r#"{"kind":"close-input","sequence":-1.0}"#, 0),
            (r#"{"kind":"close-input","sequence":1e30}"#, u64::MAX),
        ] {
            let PipeClientFrame::CloseInput { sequence: found } =
                decode(text).expect("an out-of-range sequence still decodes")
            else {
                panic!("{text}");
            };
            assert_eq!(found, sequence, "{text}");
        }
        for text in [
            r#"{"kind":"signal","sequence":1,"signal":"TERM","grace_ms":-1}"#,
            r#"{"kind":"signal","sequence":1,"signal":"TERM","grace_ms":1e30}"#,
        ] {
            let PipeClientFrame::Signal { grace_ms, .. } =
                decode(text).expect("an out-of-range grace still decodes")
            else {
                panic!("{text}");
            };
            assert!(
                grace_ms > 60_000,
                "{text} must land above the declared maximum, not on a valid zero grace"
            );
        }

        // A fractional part is genuinely outside the vocabulary, and is refused as such.
        for text in [
            r#"{"kind":"close-input","sequence":1.5}"#,
            r#"{"kind":"signal","sequence":1,"signal":"TERM","grace_ms":0.5}"#,
            r#"{"kind":"resize","sequence":1,"window":{"columns":80.5,"rows":24}}"#,
        ] {
            assert!(decode(text).is_err(), "{text}");
        }
    }

    /// The capsule hash domain is a wire-visible protocol byte string that another party
    /// reproduces. Nothing else in the suite reads it: every capsule test computes the digest
    /// and feeds it straight back, so the whole workspace passes with an arbitrary domain.
    /// This binds the implementation to the contract that publishes it.
    #[test]
    fn capsule_manifest_hash_domain_matches_the_contract() {
        let hashing: serde_json::Value = serde_json::from_slice(include_bytes!(
            "../../../contracts/substrate-wire/0.4.0/hashing.json"
        ))
        .expect("hashing authority JSON");
        assert_eq!(
            hashing["capsule_manifest"]["domain"]
                .as_str()
                .expect("declared capsule manifest hash domain"),
            EXECUTION_CAPSULE_HASH_DOMAIN
        );
    }

    #[test]
    fn successor_bundle_manifest_has_reviewed_digest() {
        let bytes = include_bytes!("../../../contracts/substrate-wire/0.4.0/bundle.json");
        assert_eq!(
            hex::encode(Sha256::digest(bytes)),
            "002337bd011a0b68f8680cc157ee4d0424d49392c36a0f85e5fa0449ea4ea0da"
        );
    }

    #[test]
    fn advertised_contract_pair_names_the_frozen_inner_manifest() {
        let version = ADVERTISED_CONTRACT_BUNDLE
            .strip_prefix("substrate-wire/")
            .expect("advertised contract prefix");
        assert_eq!(version, "0.35.0", "the reviewed promotion target moved");
        let bytes = include_bytes!("../../../contracts/substrate-wire/0.35.0/bundle.json");
        assert_eq!(
            hex::encode(Sha256::digest(bytes)),
            ADVERTISED_CONTRACT_BUNDLE_SHA256
        );
    }

    /// ADR 0032: a usage record from a host without the io controller carries no block I/O
    /// counters, and the absence survives a round trip. Zero would claim that no I/O happened.
    #[test]
    fn a_usage_record_without_block_io_omits_both_counters() {
        let record = serde_json::json!({
            "complete": true,
            "observed_at": "2026-10-11T12:00:00Z",
            "wall_time_us": 1_000,
            "cpu_time_us": 500,
            "memory_peak_bytes": 2_048,
            "processes_peak": 1,
            "process_limit_hits": 0,
            "memory_oom_kills": 0
        });
        let usage: super::ResourceUsage = serde_json::from_value(record.clone())
            .expect("a record without block I/O counters is admitted");
        let written = serde_json::to_value(&usage).expect("serializes");
        assert_eq!(written, record);
        for key in ["io_read_bytes", "io_write_bytes"] {
            assert!(
                written.get(key).is_none(),
                "{key} must be absent, never zero"
            );
        }
    }

    /// ADR 0032: where block I/O is served, the record is unchanged from `0.17.0`.
    #[test]
    fn a_usage_record_with_block_io_keeps_both_counters() {
        let record = serde_json::json!({
            "complete": false,
            "observed_at": "2026-10-11T12:00:00Z",
            "wall_time_us": 1_000,
            "cpu_time_us": 500,
            "memory_current_bytes": 1_024,
            "memory_peak_bytes": 2_048,
            "processes_current": 1,
            "processes_peak": 1,
            "process_limit_hits": 0,
            "memory_oom_kills": 0,
            "io_read_bytes": 0,
            "io_write_bytes": 8_192
        });
        let usage: super::ResourceUsage =
            serde_json::from_value(record.clone()).expect("a complete record is admitted");
        assert_eq!(serde_json::to_value(&usage).expect("serializes"), record);
    }

    #[test]
    fn git_observation_queries_enforce_the_public_item_and_byte_bounds() {
        let baseline = super::GitBaselineFileQuery {
            max_bytes: super::MAX_IO_BYTES,
        };
        baseline.validate().expect("maximum baseline read");
        assert!(
            super::GitBaselineFileQuery { max_bytes: 0 }
                .validate()
                .is_err()
        );

        let changes = super::GitChangesQuery {
            max_files: super::MAX_LIST_ITEMS,
            max_file_bytes: super::MAX_IO_BYTES,
            max_total_bytes: super::MAX_IO_BYTES,
        };
        changes.validate().expect("maximum Git change observation");
        assert!(
            super::GitChangesQuery {
                max_files: super::MAX_LIST_ITEMS + 1,
                ..changes
            }
            .validate()
            .is_err()
        );
    }

    fn root(host: &str, mount: &str) -> ReadOnlyRoot {
        ReadOnlyRoot {
            host_path: host.to_owned(),
            mount: mount.to_owned(),
        }
    }

    #[test]
    fn a_declared_root_is_admitted_when_both_paths_are_absolute_and_canonical() {
        assert!(
            validate_read_only_roots(&[
                root("/home/someone/.cargo", "/toolchain/cargo"),
                root("/home/someone/.rustup", "/toolchain/rustup"),
            ])
            .is_ok()
        );
        assert!(
            validate_read_only_roots(&[]).is_ok(),
            "and none is the default"
        );
    }

    #[test]
    fn workspace_access_is_canonical_and_never_normalised_silently() {
        assert!(validate_workspace_access(&WorkspaceAccess::ReadWrite).is_ok());
        assert!(validate_workspace_access(&WorkspaceAccess::ReadOnly).is_ok());
        assert!(
            validate_workspace_access(&WorkspaceAccess::Scoped {
                writable_subtrees: vec!["artifacts".to_owned(), "target/debug".to_owned()],
            })
            .is_ok()
        );
        for paths in [
            vec![],
            vec!["/absolute"],
            vec!["target/../outside"],
            vec!["target", "target/debug"],
            vec!["z", "a"],
            vec!["same", "same"],
        ] {
            assert!(
                validate_workspace_access(&WorkspaceAccess::Scoped {
                    writable_subtrees: paths.into_iter().map(str::to_owned).collect(),
                })
                .is_err()
            );
        }
    }

    #[test]
    fn a_root_that_could_escape_or_be_re_pointed_is_refused_rather_than_normalised() {
        // Nothing is adjusted. A request silently re-pointed is a different request, and the
        // caller would have no way to tell which one ran.
        for (host, mount) in [
            ("relative/path", "/toolchain"),
            ("/home/../etc", "/toolchain"),
            ("/home/someone/.cargo", "/toolchain/.."),
            ("/home/someone/.cargo", "toolchain"),
            ("/home/someone/.cargo", "/toolchain/"),
            ("/home//someone", "/toolchain"),
            ("/home/someone/.cargo", "/"),
        ] {
            assert_eq!(
                validate_read_only_roots(&[root(host, mount)]).expect_err("refused"),
                WireValidationError::InvalidReadOnlyRootPath,
                "{host} -> {mount}"
            );
        }
    }

    #[test]
    fn a_root_may_not_take_a_mount_substrate_owns() {
        // Landing on one of these would shadow either the read-only base system the process needs
        // or the workspace it is supposed to write to.
        for mount in [
            "/usr",
            "/bin",
            "/lib",
            "/lib64",
            "/proc",
            "/dev",
            "/tmp",
            "/workspace",
        ] {
            assert_eq!(
                validate_read_only_roots(&[root("/home/someone/.cargo", mount)])
                    .expect_err("refused"),
                WireValidationError::ReservedReadOnlyRootMount,
                "{mount}"
            );
        }
        assert_eq!(
            validate_read_only_roots(&[root("/home/someone/.cargo", EXECUTION_CAPSULE_MOUNT)])
                .expect_err("refused"),
            WireValidationError::ReservedReadOnlyRootMount,
            "including the capsule's, which ADR 0009 owns"
        );
        for mount in [
            "/runtime/bin",
            "/usr/local",
            "/workspace/cache",
            EXEC_SCRATCH_MOUNT,
            "/scratch/cache",
            APERTURE_HOSTS_PATH,
            "/etc/hosts/generated",
            "/etc",
            APERTURE_CA_BUNDLE_PATH,
            "/etc/ssl/certs/ca-certificates.crt/generated",
            "/etc/ssl",
        ] {
            assert_eq!(
                validate_read_only_roots(&[root("/home/someone/.cargo", mount)])
                    .expect_err("refused"),
                WireValidationError::ReservedReadOnlyRootMount,
                "{mount}"
            );
        }
        assert!(
            validate_read_only_roots(&[root("/home/someone/.cargo", "/runtime2")]).is_ok(),
            "component comparison must not reject a similarly prefixed name"
        );
    }

    #[test]
    fn two_roots_cannot_name_one_mount_point() {
        // Whichever won, the other would be a directory the caller believed was mounted.
        assert_eq!(
            validate_read_only_roots(&[
                root("/home/someone/.cargo", "/toolchain"),
                root("/home/someone/.rustup", "/toolchain"),
            ])
            .expect_err("refused"),
            WireValidationError::DuplicateReadOnlyRootMount
        );
    }

    #[test]
    fn two_roots_cannot_overlap_mount_trees() {
        assert_eq!(
            validate_read_only_roots(&[
                root("/home/someone/.cargo", "/toolchain"),
                root("/home/someone/.rustup", "/toolchain/rustup"),
            ])
            .expect_err("refused"),
            WireValidationError::OverlappingReadOnlyRootMount
        );
    }

    /// Issue #236 (ADR 0010, amended 2026-11-20): eight distinct roots are one start's
    /// declaration, and a ninth is the bound's refusal.
    #[test]
    fn eight_read_only_roots_are_admitted_and_a_ninth_is_refused() {
        let roots: Vec<ReadOnlyRoot> = (1..=9)
            .map(|index| root(&format!("/srv/r{index}"), &format!("/opt/r{index}")))
            .collect();
        assert_eq!(validate_read_only_roots(&roots[..8]), Ok(()));
        assert_eq!(
            validate_read_only_roots(&roots).expect_err("refused"),
            WireValidationError::InvalidReadOnlyRootBounds
        );
    }

    #[test]
    fn the_bound_is_the_one_the_capability_snapshot_publishes() {
        let too_many: Vec<ReadOnlyRoot> = (0..=MAX_READ_ONLY_ROOTS)
            .map(|index| root("/home/someone/.cargo", &format!("/toolchain/{index}")))
            .collect();
        assert_eq!(
            validate_read_only_roots(&too_many).expect_err("refused"),
            WireValidationError::InvalidReadOnlyRootBounds
        );
    }
}

#[cfg(test)]
mod secret_slot_tests {
    use super::{
        MAX_SECRET_SLOTS, SECRET_SLOTS_ENV, SecretSlotRequest, WireValidationError,
        secret_slot_environment, valid_secret_slot_name, validate_secret_slots,
    };

    fn slot(name: &str, fd: u32) -> SecretSlotRequest {
        SecretSlotRequest {
            slot: name.to_owned(),
            fd,
        }
    }

    #[test]
    fn a_slot_name_is_lowercase_bounded_and_never_empty() {
        for admitted in ["a", "vendor_api_key", "registry_token", "k9"] {
            assert!(valid_secret_slot_name(admitted), "{admitted}");
        }
        for refused in ["", "Vendor", "9lives", "vendor-api-key", "vendor.key", " x"] {
            assert!(!valid_secret_slot_name(refused), "{refused:?}");
        }
        assert!(valid_secret_slot_name(&"a".repeat(64)));
        assert!(!valid_secret_slot_name(&"a".repeat(65)));
    }

    #[test]
    fn descriptors_are_bounded_above_stdio_and_below_the_staging_floor() {
        assert!(validate_secret_slots(&[slot("vendor_api_key", 3)]).is_ok());
        assert!(validate_secret_slots(&[slot("vendor_api_key", 63)]).is_ok());
        assert!(
            validate_secret_slots(&[]).is_ok(),
            "and none is the default"
        );
        for illegal in [0, 1, 2, 64, 4096] {
            assert_eq!(
                validate_secret_slots(&[slot("vendor_api_key", illegal)]).expect_err("refused"),
                WireValidationError::InvalidSecretSlotDescriptor,
                "fd {illegal}"
            );
        }
    }

    #[test]
    fn one_descriptor_and_one_name_are_each_claimed_once() {
        // Whichever won, the other would be a credential the caller believed had arrived.
        assert_eq!(
            validate_secret_slots(&[slot("vendor_api_key", 7), slot("registry_token", 7)])
                .expect_err("refused"),
            WireValidationError::DuplicateSecretSlotDescriptor
        );
        assert_eq!(
            validate_secret_slots(&[slot("vendor_api_key", 7), slot("vendor_api_key", 9)])
                .expect_err("refused"),
            WireValidationError::DuplicateSecretSlotName
        );
    }

    #[test]
    fn the_bound_is_the_one_the_design_publishes() {
        let too_many: Vec<SecretSlotRequest> = (0..=MAX_SECRET_SLOTS)
            .map(|index| slot(&format!("slot_{index}"), 3 + index))
            .collect();
        assert_eq!(
            validate_secret_slots(&too_many).expect_err("refused"),
            WireValidationError::InvalidSecretSlotBounds
        );
    }

    #[test]
    fn the_mapping_is_sorted_by_name_and_absent_when_nothing_is_named() {
        assert_eq!(secret_slot_environment(&[]), None);
        assert_eq!(
            secret_slot_environment(&[slot("vendor_api_key", 7), slot("registry_token", 9)])
                .as_deref(),
            Some("registry_token=9,vendor_api_key=7"),
        );
        assert_eq!(SECRET_SLOTS_ENV, "SUBSTRATE_SECRET_SLOTS");
    }

    #[test]
    fn a_slot_carries_a_name_and_a_number_and_nothing_else() {
        let rendered = serde_json::to_string(&slot("vendor_api_key", 7)).expect("serialize");
        assert_eq!(rendered, r#"{"slot":"vendor_api_key","fd":7}"#);
        // `deny_unknown_fields`: a value, a path or a length cannot be smuggled in beside them.
        assert!(
            serde_json::from_str::<SecretSlotRequest>(
                r#"{"slot":"vendor_api_key","fd":7,"value":"x"}"#
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod egress_aperture_tests {
    use super::{
        ApertureBytes, ApertureMechanism, ApertureMode, AppliedAperture, AppliedNetwork,
        NetworkMode, WireValidationError, valid_aperture_name, validate_aperture_request,
    };

    /// `"none"` stays a bare string, so every reader of an earlier bundle keeps parsing every run
    /// that used no aperture; the aperture branch is an object because it carries four claims.
    #[test]
    fn applied_network_is_a_string_or_an_object_and_round_trips() {
        let none = serde_json::to_value(AppliedNetwork::None).unwrap();
        assert_eq!(none, serde_json::json!("none"));
        assert_eq!(
            serde_json::from_value::<AppliedNetwork>(none).unwrap(),
            AppliedNetwork::None
        );
        let applied = AppliedNetwork::Aperture(AppliedAperture {
            mode: ApertureMode::Aperture,
            name: "model".to_owned(),
            destination: "203.0.113.7:443".to_owned(),
            mechanism: ApertureMechanism::LoopbackForwarder,
            bytes: ApertureBytes {
                to_destination: 12,
                from_destination: 34,
            },
            max_bytes: None,
            listen: None,
            key: None,
        });
        let rendered = serde_json::to_value(applied.clone()).unwrap();
        assert_eq!(rendered["mode"], "aperture");
        assert_eq!(rendered["destination"], "203.0.113.7:443");
        assert_eq!(rendered["mechanism"], "loopback-forwarder");
        assert_eq!(rendered["bytes"]["from_destination"], 34);
        assert_eq!(
            serde_json::from_value::<AppliedNetwork>(rendered).unwrap(),
            applied
        );
    }

    /// A name is a name. Anything that reads as a destination is a rejected escalation, told apart
    /// from a configuration typo by name so an operator is not sent looking for the wrong bug.
    #[test]
    fn a_destination_where_a_name_belongs_is_refused_as_such() {
        for escalation in [
            "api.example.com:443",
            "10.0.0.1",
            "10.0.0.1:443",
            "example.com",
            "http://example.com/",
        ] {
            assert_eq!(
                validate_aperture_request(NetworkMode::Aperture, Some(escalation))
                    .expect_err("refused"),
                WireValidationError::ApertureDestinationInRequest,
                "{escalation}"
            );
        }
        assert_eq!(
            validate_aperture_request(NetworkMode::Aperture, Some("Model")).expect_err("refused"),
            WireValidationError::InvalidApertureName
        );
    }

    /// The floor is the default, and the two halves of a selection may not disagree.
    #[test]
    fn the_mode_and_the_name_are_one_statement() {
        assert!(validate_aperture_request(NetworkMode::None, None).is_ok());
        assert!(validate_aperture_request(NetworkMode::Aperture, Some("model")).is_ok());
        assert_eq!(
            validate_aperture_request(NetworkMode::None, Some("model")).expect_err("refused"),
            WireValidationError::ApertureModeMismatch
        );
        assert_eq!(
            validate_aperture_request(NetworkMode::Aperture, None).expect_err("refused"),
            WireValidationError::ApertureModeMismatch
        );
    }

    /// A start that names no aperture serializes no aperture field, so its ledger hash is the hash
    /// it had before this bundle existed.
    #[test]
    fn egress_defaults_to_none() {
        let request = super::ConfinementRequest {
            requires: None,
            capability_snapshot: format!("sha256:{}", "0".repeat(64)),
            network: NetworkMode::None,
            aperture: None,
            apertures: Vec::new(),
            profile: super::SandboxProfile::Workspace,
            required: true,
            exec_subpaths: None,
            exec_denied_paths: Vec::new(),
            local_endpoint_key: None,
        };
        let rendered = serde_json::to_value(&request).unwrap();
        assert!(
            rendered.get("aperture").is_none(),
            "an absent aperture appeared on the wire: {rendered}"
        );
        assert_eq!(rendered["network"], "none");
        assert!(valid_aperture_name("model"));
        assert!(!valid_aperture_name("api.example.com"));
    }
    /// A ceiling is deployment vocabulary. A request that carries one is refused *as a ceiling*,
    /// not as a destination and not as a name typo, so a rejected escalation reads as one
    /// (ADR 0014).
    #[test]
    fn a_ceiling_where_a_name_belongs_is_refused_as_such() {
        for escalation in ["model/max=1MiB", "model/max=1048576", "model/MAX=64MiB"] {
            assert_eq!(
                validate_aperture_request(NetworkMode::Aperture, Some(escalation))
                    .expect_err("refused"),
                WireValidationError::ApertureCeilingInRequest,
                "{escalation}"
            );
        }
        // A destination is still a destination: the ceiling refusal never swallows ADR 0013's.
        assert_eq!(
            validate_aperture_request(NetworkMode::Aperture, Some("api.example.com:443"))
                .expect_err("refused"),
            WireValidationError::ApertureDestinationInRequest
        );
    }

    /// The run states the ceiling it ran under beside the bytes that crossed, and a run declared
    /// without one serializes exactly the bytes a `0.7.0` reader already parses.
    #[test]
    fn the_applied_aperture_states_the_ceiling_it_ran_under() {
        let mut applied = AppliedAperture {
            mode: ApertureMode::Aperture,
            name: "model".to_owned(),
            destination: "203.0.113.7:443".to_owned(),
            mechanism: ApertureMechanism::LoopbackForwarder,
            bytes: ApertureBytes {
                to_destination: 12,
                from_destination: 34,
            },
            max_bytes: None,
            listen: None,
            key: None,
        };
        let rendered = serde_json::to_value(&applied).unwrap();
        assert!(
            rendered.get("max_bytes").is_none(),
            "an aperture declared without a ceiling reported one: {rendered}"
        );
        applied.max_bytes = Some(1_048_576);
        let rendered = serde_json::to_value(&applied).unwrap();
        assert_eq!(rendered["max_bytes"], 1_048_576);
        assert_eq!(
            serde_json::from_value::<AppliedAperture>(rendered).unwrap(),
            applied
        );
    }

    /// `/v1/machine` answers how much this daemon could ever pass, and answers nothing when no
    /// ceiling was declared.
    #[test]
    fn the_capability_fact_publishes_the_declared_ceiling() {
        let mut fact = super::EgressApertureFact {
            name: "model".to_owned(),
            destination: "203.0.113.7:443".to_owned(),
            max_bytes: None,
        };
        assert!(
            serde_json::to_value(&fact)
                .unwrap()
                .get("max_bytes")
                .is_none(),
            "an undeclared ceiling was published"
        );
        fact.max_bytes = Some(67_108_864);
        assert_eq!(
            serde_json::to_value(&fact).unwrap()["max_bytes"],
            67_108_864
        );
    }

    /// At `0.7.0` a mid-run bound had nowhere to live: a ceiling and a client cancel were both a
    /// bare `cancelled`. The observation now carries the class, code and message beside that state
    /// — and carries nothing at all for the runs that end the way they always did (ADR 0014).
    #[test]
    fn an_exec_names_the_bound_that_ended_it() {
        let mut exec = super::Exec {
            unrecorded_output: None,
            id: "exec_01JPCEIL".to_owned(),
            kind: super::ExecKind::Exec,
            workspace: "ws_01JPCEIL".to_owned(),
            state: super::ExecState::Cancelled,
            observed_at: chrono::Utc::now(),
            requested: super::ConfinementRequest {
                requires: None,
                capability_snapshot: format!("sha256:{}", "0".repeat(64)),
                network: NetworkMode::Aperture,
                aperture: Some("model".to_owned()),
                apertures: Vec::new(),
                profile: super::SandboxProfile::Workspace,
                required: true,
                exec_subpaths: None,
                exec_denied_paths: Vec::new(),
                local_endpoint_key: None,
            },
            applied: None,
            exit: None,
            usage: None,
            lease: None,
            refusal: None,
        };
        let rendered = serde_json::to_value(&exec).unwrap();
        assert!(
            rendered.get("refusal").is_none(),
            "a run that hit no bound named one: {rendered}"
        );
        exec.refusal = Some(super::ExecRefusal {
            class: super::ErrorClass::Exhausted,
            code: "exec.aperture-byte-limit".to_owned(),
            message: "The declared egress aperture byte ceiling was reached.".to_owned(),
        });
        let rendered = serde_json::to_value(&exec).unwrap();
        assert_eq!(rendered["state"], "cancelled");
        assert_eq!(rendered["refusal"]["class"], "exhausted");
        assert_eq!(rendered["refusal"]["code"], "exec.aperture-byte-limit");
        assert!(
            rendered["refusal"]["message"].is_string(),
            "the refusal carries no message: {rendered}"
        );
        assert_eq!(
            serde_json::from_value::<super::Exec>(rendered).unwrap(),
            exec
        );
    }
}

#[cfg(test)]
mod read_only_file_tests;

#[cfg(test)]
mod workdir_aperture_tests;

#[cfg(test)]
mod host_process_tests;

#[cfg(test)]
mod workload_tests;

#[cfg(test)]
mod process_event_tests;

#[cfg(test)]
mod writable_root_tests;

#[cfg(test)]
mod stream_bounds_tests;

#[cfg(test)]
mod namespace_driver_tests;

#[cfg(test)]
mod confinement_facts_tests;

#[cfg(test)]
mod exec_lists_tests;

#[cfg(test)]
mod file_text_bound_tests;

#[cfg(test)]
mod result_width_tests;

#[cfg(test)]
mod adversary_result_width_tests;

#[cfg(test)]
mod result_bound_fact_tests;

#[cfg(test)]
mod adoption_tests {
    use super::{
        MAX_ROOT_NAME_BYTES, RootName, Workspace, WorkspaceAdoptInput, WorkspaceOrigin,
        is_root_name,
    };

    #[test]
    fn the_root_name_set_is_one_component_of_the_published_alphabet() {
        // Prevents the adopt admission and the host from disagreeing about which names may reach
        // openat2: both call this predicate, and it is ADR 0035's set exactly.
        for name in ["harness", "engineering-protocols", "ws_01ABC", "_x", "a"] {
            assert!(is_root_name(name), "{name:?}");
        }
        let longest = "a".repeat(MAX_ROOT_NAME_BYTES);
        assert!(is_root_name(&longest));
        for name in [
            "",
            ".",
            "..",
            ".hidden",
            ".substrate-apertures",
            "a/b",
            "-rf",
            "a b",
            "ws_test\0",
            "caf\u{e9}",
        ] {
            assert!(!is_root_name(name), "{name:?}");
        }
        assert!(!is_root_name(&"a".repeat(MAX_ROOT_NAME_BYTES + 1)));
        assert!(RootName::from("adopted-repo").is_valid());
    }

    #[test]
    fn the_workspace_resource_publishes_origin_and_root_name() {
        // Prevents a resource that leaves a client unable to tell whether destroy removes the
        // directory: both members are required on every workspace answer (ADR 0035 decision 4).
        let value = serde_json::json!({
            "id": "ws_01",
            "kind": "workspace",
            "labels": {},
            "observed_at": "2026-10-17T00:00:00Z",
            "state": "ready",
            "origin": "adopted",
            "root_name": "adopted-repo"
        });
        let workspace: Workspace = serde_json::from_value(value.clone()).expect("workspace");
        assert_eq!(workspace.origin, WorkspaceOrigin::Adopted);
        assert!(workspace.origin.is_adopted());
        assert_eq!(workspace.root_name.as_str(), "adopted-repo");
        assert_eq!(serde_json::to_value(&workspace).expect("json"), value);
        let mut missing = value;
        missing.as_object_mut().expect("object").remove("origin");
        assert!(serde_json::from_value::<Workspace>(missing).is_err());
        assert_eq!(WorkspaceOrigin::Created.as_str(), "created");
    }

    #[test]
    fn adopt_input_is_closed_and_takes_no_lease_or_storage() {
        let input: WorkspaceAdoptInput = serde_json::from_value(serde_json::json!({
            "root_name": "adopted-repo",
            "labels": {"purpose": "gate"}
        }))
        .expect("adopt input");
        assert_eq!(input.root_name.as_str(), "adopted-repo");
        for extra in ["lease_ttl_ms", "storage", "source"] {
            let mut value = serde_json::json!({"root_name": "r", "labels": {}});
            value[extra] = serde_json::json!(1);
            assert!(
                serde_json::from_value::<WorkspaceAdoptInput>(value).is_err(),
                "{extra}"
            );
        }
    }
}
