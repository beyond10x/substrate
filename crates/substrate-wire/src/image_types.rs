//! The image family of ADR 0055: a root filesystem received as a gzip-compressed tar in chunks,
//! named by the sha256 of its bytes, which an exec or a session start names to run on.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    ErrorClass, IMAGE_ARCHIVE_INVALID, IMAGE_ARCHIVE_LIMIT, IMAGE_ARCHIVE_UNSERVED,
    IMAGE_CHUNK_OUT_OF_ORDER, IMAGE_DIGEST_INVALID, IMAGE_DIGEST_MISMATCH, IMAGE_DIGEST_PREFIX,
    IMAGE_ENTRY_REFUSED, IMAGE_ENV_PWD_UNSERVED, IMAGE_EXEC_LISTS_UNSERVED, IMAGE_IN_USE,
    IMAGE_INDEX_UNSERVED, IMAGE_LAYER_MEDIA_TYPE_UNSERVED, IMAGE_LAYERS_EXCEEDED, IMAGE_LIMIT,
    IMAGE_MOUNT_TARGET_ABSENT, IMAGE_NOT_FOUND, IMAGE_OCI_UNSERVED, IMAGE_SIZE_MISMATCH,
    IMAGE_STORE_FULL, IMAGE_VIEW_ENTRIES_EXCEEDED,
};

/// An image named by its digest: the start member `image` and the applied record's echo of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageRef {
    /// `sha256:` and 64 lower-case hex digits ([`valid_image_digest`]).
    pub digest: String,
}

/// Whether `digest` is `sha256:` and 64 lower-case hex digits (ADR 0055 decision 1).
#[must_use]
pub fn valid_image_digest(digest: &str) -> bool {
    digest.strip_prefix(IMAGE_DIGEST_PREFIX).is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// The bounds of the `image.archive` fact (ADR 0055 decision 8): each at most its wire constant,
/// [`crate::MAX_IMAGE_ARCHIVE_BYTES`], [`crate::MAX_IMAGE_UNPACKED_BYTES`] and
/// [`crate::MAX_IMAGE_ENTRIES`], and lower where the deployment lowered it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageArchiveFacts {
    pub max_archive_bytes: u64,
    pub max_unpacked_bytes: u64,
    pub max_entries: u64,
}

/// Where an image is in its life (ADR 0055 decision 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageState {
    /// Created; chunks are appended until `images.complete`.
    Receiving,
    /// Verified, unpacked and published: a start may name it.
    Available,
}

impl ImageState {
    /// The word the record states.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Receiving => "receiving",
            Self::Available => "available",
        }
    }
}

/// One subject's record of an image (ADR 0055 decision 1). The unpacked tree is per digest and
/// shared; the record is the subject's own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Image {
    /// While `receiving` the digest the create named; once `available` the digest the daemon
    /// observed, which is the same.
    pub digest: String,
    pub state: ImageState,
    /// The archive bytes the create declared.
    pub size_bytes: u64,
    /// The archive bytes received so far: the `offset` the next chunk names.
    pub received_bytes: u64,
    /// The entries the unpack created; present once `available`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<u64>,
    /// The bytes of the regular files the unpack wrote; present once `available`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpacked_bytes: Option<u64>,
    pub created_at: DateTime<Utc>,
}

/// What an image record receives (ADR 0059 decision 3, bundle `0.32.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageKind {
    /// One gzip-compressed tar named by the sha256 of its bytes (ADR 0055).
    #[default]
    Archive,
    /// An OCI image named by the digest of its manifest, received as the manifest, its config and
    /// its layers, each a blob by its own digest (ADR 0059).
    Oci,
}

impl ImageKind {
    /// The word the input states.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Archive => "archive",
            Self::Oci => "oci",
        }
    }

    /// The most blobs one record of this kind stages: one for an archive, the manifest, the
    /// config and [`crate::MAX_IMAGE_LAYERS`] layers for an OCI image.
    #[must_use]
    pub const fn max_blobs(self) -> u64 {
        match self {
            Self::Archive => 1,
            Self::Oci => crate::MAX_IMAGE_BLOBS,
        }
    }
}

/// The input of `images.create` (ADR 0055 decision 2; `kind` from bundle `0.32.0`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageCreateInput {
    /// The archive's digest, or for an OCI image the digest of its manifest.
    pub digest: String,
    /// The archive's size in bytes, or for an OCI image the bytes of its manifest, config and
    /// layers summed: 1 to the fact's `max_archive_bytes`.
    pub size_bytes: u64,
    /// `archive` where absent. A create without it serializes as on `0.31.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ImageKind>,
}

/// The input of `images.chunk` (ADR 0055 decision 2; `blob` from bundle `0.32.0`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageChunkInput {
    /// The bytes of this blob the image received before this chunk.
    pub offset: u64,
    /// Standard base64 of 1 to [`crate::MAX_IMAGE_CHUNK_BYTES`] archive bytes.
    pub content: String,
    /// The digest of the blob this chunk belongs to; absent, the record's own digest (the archive,
    /// or the manifest). A chunk without it serializes as on `0.31.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
}

/// The result of `images.chunk`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageChunkResult {
    /// The bytes the image has received with this chunk.
    pub received_bytes: u64,
}

/// The result of `images.delete`: the subject's record is gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageAbsence {
    pub digest: String,
    pub absent: bool,
    pub observed_at: DateTime<Utc>,
}

/// The result of `images.list`: every record of the subject, in digest order. A subject holds at
/// most [`crate::MAX_IMAGE_RECORDS_PER_SUBJECT`] records, so the list is not paged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageList {
    pub items: Vec<Image>,
}

/// One refusal of ADR 0055 decision 8 with its status and class. `message` is the fixed text of
/// a refusal whose answer names nothing of the request; `None` where the answer names what was
/// observed (the digest, the bound, the entry, the path).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageRefusal {
    pub code: &'static str,
    pub status: u16,
    pub class: ErrorClass,
    pub message: Option<&'static str>,
}

/// Every image refusal: the fifteen of ADR 0055 decision 8 in its order, then the host driver's
/// own bound on the view, [`IMAGE_VIEW_ENTRIES_EXCEEDED`].
pub const IMAGE_REFUSALS: [ImageRefusal; 16] = [
    ImageRefusal {
        code: IMAGE_DIGEST_INVALID,
        status: 422,
        class: ErrorClass::Refused,
        message: Some("An image is named by `sha256:` and 64 lower-case hex digits."),
    },
    ImageRefusal {
        code: IMAGE_ARCHIVE_UNSERVED,
        status: 501,
        class: ErrorClass::Unserved,
        message: Some(
            "This host did not prove the image store and a run on an image, so no image is \
             received and no start names one.",
        ),
    },
    ImageRefusal {
        code: IMAGE_CHUNK_OUT_OF_ORDER,
        status: 409,
        class: ErrorClass::Conflict,
        message: Some(
            "A chunk is appended only to a receiving image, at the offset of the bytes it \
             received.",
        ),
    },
    ImageRefusal {
        code: IMAGE_SIZE_MISMATCH,
        status: 422,
        class: ErrorClass::Refused,
        message: Some("The bytes received are not the size the create declared."),
    },
    ImageRefusal {
        code: IMAGE_DIGEST_MISMATCH,
        status: 422,
        class: ErrorClass::Refused,
        message: None,
    },
    ImageRefusal {
        code: IMAGE_ARCHIVE_INVALID,
        status: 422,
        class: ErrorClass::Refused,
        message: None,
    },
    ImageRefusal {
        code: IMAGE_ENTRY_REFUSED,
        status: 422,
        class: ErrorClass::Refused,
        message: None,
    },
    ImageRefusal {
        code: IMAGE_ARCHIVE_LIMIT,
        status: 429,
        class: ErrorClass::Exhausted,
        message: None,
    },
    ImageRefusal {
        code: IMAGE_LIMIT,
        status: 429,
        class: ErrorClass::Exhausted,
        message: Some("The subject already receives the most images it may receive at once."),
    },
    ImageRefusal {
        code: IMAGE_STORE_FULL,
        status: 429,
        class: ErrorClass::Exhausted,
        message: Some("The image store has no room for this image within its bounds."),
    },
    ImageRefusal {
        code: IMAGE_NOT_FOUND,
        status: 404,
        class: ErrorClass::Refused,
        message: Some("No image of this digest is a record of this subject."),
    },
    ImageRefusal {
        code: IMAGE_IN_USE,
        status: 409,
        class: ErrorClass::Conflict,
        message: Some("A live run holds the image."),
    },
    ImageRefusal {
        code: IMAGE_MOUNT_TARGET_ABSENT,
        status: 422,
        class: ErrorClass::Refused,
        message: None,
    },
    ImageRefusal {
        code: IMAGE_ENV_PWD_UNSERVED,
        status: 422,
        class: ErrorClass::Refused,
        message: Some(
            "A run on an image starts its program with no environment stage, so `PWD` is not set \
             by the start.",
        ),
    },
    ImageRefusal {
        code: IMAGE_EXEC_LISTS_UNSERVED,
        status: 501,
        class: ErrorClass::Unserved,
        message: Some(
            "A run on an image is not held to an executable list: the driver judges a list \
             against the host's system paths, which the image replaces.",
        ),
    },
    ImageRefusal {
        code: IMAGE_VIEW_ENTRIES_EXCEEDED,
        status: 422,
        class: ErrorClass::Refused,
        message: None,
    },
];

/// The refusals of ADR 0059 that bundle `0.32.0` adds for OCI images, each beside the sixteen of
/// [`IMAGE_REFUSALS`], which `0.31.0` publishes and every later bundle keeps.
pub const OCI_IMAGE_REFUSALS: [ImageRefusal; 4] = [
    ImageRefusal {
        code: IMAGE_OCI_UNSERVED,
        status: 501,
        class: ErrorClass::Unserved,
        message: Some(
            "This host did not prove that an OCI image unpacks and a run reads a file of it, so \
             no OCI image is received.",
        ),
    },
    ImageRefusal {
        code: IMAGE_INDEX_UNSERVED,
        status: 422,
        class: ErrorClass::Refused,
        message: Some(
            "The manifest is an image index or a manifest list; name the manifest of one \
             platform.",
        ),
    },
    ImageRefusal {
        code: IMAGE_LAYER_MEDIA_TYPE_UNSERVED,
        status: 422,
        class: ErrorClass::Refused,
        message: None,
    },
    ImageRefusal {
        code: IMAGE_LAYERS_EXCEEDED,
        status: 422,
        class: ErrorClass::Refused,
        message: None,
    },
];

/// The row of `code` in [`IMAGE_REFUSALS`] or [`OCI_IMAGE_REFUSALS`].
#[must_use]
pub fn image_refusal(code: &str) -> Option<ImageRefusal> {
    IMAGE_REFUSALS
        .iter()
        .chain(OCI_IMAGE_REFUSALS.iter())
        .find(|refusal| refusal.code == code)
        .copied()
}

/// The message of `image.digest-mismatch`, which states the digest the daemon observed.
#[must_use]
pub fn image_digest_mismatch_message(observed: &str) -> String {
    format!(
        "The archive's digest is {observed}, not the digest the create named; the image and its \
         bytes were removed."
    )
}

/// The message of `image.digest-mismatch` for a blob of an OCI image whose bytes are not those of
/// its descriptor `blob`: it states the digest the daemon observed.
#[must_use]
pub fn image_blob_digest_mismatch_message(blob: &str, observed: &str) -> String {
    format!(
        "The digest of the blob {blob} is {observed}, not the digest its descriptor names; the \
         image and its bytes were removed."
    )
}

/// The message of `image.size-mismatch` for a blob of an OCI image staged at a size other than
/// its descriptor's: a blob never sent has 0 bytes.
#[must_use]
pub fn image_blob_size_mismatch_message(blob: &str, expected: u64, staged: u64) -> String {
    format!(
        "The blob {blob} has {staged} bytes staged, and its descriptor states {expected}; the \
         image and its bytes were removed."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digest_is_sha256_and_64_lower_case_hex_digits() {
        let hex = "0123456789abcdef".repeat(4);
        assert!(valid_image_digest(&format!("sha256:{hex}")));
        for refused in [
            String::new(),
            hex.clone(),
            format!("sha256:{}", &hex[1..]),
            format!("sha256:{hex}0"),
            format!("sha256:{}", hex.to_uppercase()),
            format!("sha512:{hex}"),
            format!("SHA256:{hex}"),
            format!("sha256:{}g", &hex[1..]),
        ] {
            assert!(!valid_image_digest(&refused), "{refused}");
        }
    }

    #[test]
    fn every_refusal_is_listed_once_with_the_status_of_its_class() {
        let mut codes = std::collections::BTreeSet::new();
        for refusal in IMAGE_REFUSALS.into_iter().chain(OCI_IMAGE_REFUSALS) {
            assert!(codes.insert(refusal.code), "{} twice", refusal.code);
            let expected = match refusal.class {
                ErrorClass::Refused => [404, 422].as_slice(),
                ErrorClass::Conflict => &[409],
                ErrorClass::Exhausted => &[429],
                ErrorClass::Unserved => &[501],
                ErrorClass::Failed => &[],
            };
            assert!(expected.contains(&refusal.status), "{}", refusal.code);
            assert_eq!(image_refusal(refusal.code), Some(refusal));
        }
        assert_eq!(image_refusal("image.store-failed"), None);
    }

    #[test]
    fn a_start_without_an_image_serializes_without_the_member() {
        let record = Image {
            digest: format!("sha256:{}", "a".repeat(64)),
            state: ImageState::Receiving,
            size_bytes: 10,
            received_bytes: 0,
            entries: None,
            unpacked_bytes: None,
            created_at: DateTime::<Utc>::from_timestamp(0, 0).expect("epoch"),
        };
        let value = serde_json::to_value(&record).expect("record");
        assert_eq!(value["state"], "receiving");
        assert!(value.get("entries").is_none());
        assert!(
            serde_json::from_value::<ImageCreateInput>(serde_json::json!({
                "digest": record.digest,
                "size_bytes": 1,
                "extra": true,
            }))
            .is_err()
        );
    }
}
