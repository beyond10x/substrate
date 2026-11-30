//! The image store behind the `Driver` port (ADR 0055 decisions 2, 3 and 6): uploads the daemon
//! names by an opaque key, each receiving the chunks of one archive, and the store's answers as
//! the port's errors.
//!
//! The daemon owns the records, the subjects and the order of the chunks; the driver owns the
//! bytes. An upload exists only in this process: a store that opens removes every staging
//! directory an earlier process left, so after a restart no upload of the daemon's records
//! remains, and the daemon removes those records at startup.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use substrate_wire::{
    IMAGE_ARCHIVE_INVALID, IMAGE_ARCHIVE_LIMIT, IMAGE_ARCHIVE_UNSERVED, IMAGE_CHUNK_OUT_OF_ORDER,
    IMAGE_DIGEST_INVALID, IMAGE_DIGEST_MISMATCH, IMAGE_ENTRY_REFUSED, IMAGE_IN_USE,
    IMAGE_INDEX_UNSERVED, IMAGE_LAYER_MEDIA_TYPE_UNSERVED, IMAGE_LAYERS_EXCEEDED, IMAGE_LIMIT,
    IMAGE_NOT_FOUND, IMAGE_OCI_UNSERVED, IMAGE_SIZE_MISMATCH,
};

use crate::image::{ImageError, ImageKind, ImageStore, ImageUpload};
use crate::{DriverError, DriverErrorClass, ImageUnpacked};

/// The most uploads one driver receives at once, across every subject. The daemon holds each
/// subject to `MAX_RECEIVING_IMAGES_PER_SUBJECT`; this bounds the staging files of all of them.
pub(crate) const MAX_IMAGE_UPLOADS: usize = 256;

/// The address of a refusal about the archive's bytes.
const ADDRESS: &str = "image";

/// The uploads in progress, by the daemon's key.
#[derive(Default)]
pub(crate) struct Uploads {
    open: Mutex<HashMap<String, Arc<Mutex<ImageUpload>>>>,
}

fn unserved() -> DriverError {
    DriverError::unserved(
        IMAGE_ARCHIVE_UNSERVED,
        "This host did not prove the image store and a run on an image, so no image is received \
         and no start names one.",
        ADDRESS,
    )
}

fn unknown_upload() -> DriverError {
    DriverError {
        class: DriverErrorClass::NotFound,
        code: IMAGE_NOT_FOUND,
        message: "No upload of this image is in progress.".to_owned(),
        address: Some(ADDRESS.to_owned()),
        retriable: false,
    }
}

/// The store's answer as the port's error, with the status class ADR 0055 decision 8 names.
pub(crate) fn driver_error(error: ImageError) -> DriverError {
    let message = error.to_string();
    let message = message
        .split_once(": ")
        .map_or(message.as_str(), |(_, rest)| rest)
        .to_owned();
    let refused = |code: &'static str, address: &str| DriverError {
        class: DriverErrorClass::Refused,
        code,
        message: message.clone(),
        address: Some(address.to_owned()),
        retriable: false,
    };
    match error {
        ImageError::DigestInvalid => refused(IMAGE_DIGEST_INVALID, "digest"),
        ImageError::SizeMismatch {
            blob: Some(blob),
            expected,
            received,
        } => DriverError {
            message: substrate_wire::image_blob_size_mismatch_message(&blob, expected, received),
            ..refused(IMAGE_SIZE_MISMATCH, ADDRESS)
        },
        ImageError::SizeMismatch { blob: None, .. } => refused(IMAGE_SIZE_MISMATCH, "size_bytes"),
        ImageError::DigestMismatch {
            observed,
            blob: None,
        } => DriverError {
            message: substrate_wire::image_digest_mismatch_message(&observed),
            ..refused(IMAGE_DIGEST_MISMATCH, "digest")
        },
        ImageError::DigestMismatch {
            observed,
            blob: Some(blob),
        } => DriverError {
            message: substrate_wire::image_blob_digest_mismatch_message(&blob, &observed),
            ..refused(IMAGE_DIGEST_MISMATCH, ADDRESS)
        },
        ImageError::ChunkOutOfOrder { .. } => DriverError {
            class: DriverErrorClass::Conflict,
            ..refused(IMAGE_CHUNK_OUT_OF_ORDER, "offset")
        },
        ImageError::IndexUnserved => DriverError {
            message: substrate_wire::image_refusal(IMAGE_INDEX_UNSERVED)
                .and_then(|row| row.message)
                .unwrap_or(IMAGE_INDEX_UNSERVED)
                .to_owned(),
            ..refused(IMAGE_INDEX_UNSERVED, ADDRESS)
        },
        ImageError::LayersExceeded { .. } => refused(IMAGE_LAYERS_EXCEEDED, ADDRESS),
        ImageError::LayerMediaTypeUnserved { .. } => {
            refused(IMAGE_LAYER_MEDIA_TYPE_UNSERVED, ADDRESS)
        }
        ImageError::ArchiveInvalid { .. } => refused(IMAGE_ARCHIVE_INVALID, ADDRESS),
        ImageError::EntryRefused { .. } => refused(IMAGE_ENTRY_REFUSED, ADDRESS),
        ImageError::ArchiveLimit { .. } => DriverError {
            class: DriverErrorClass::Exhausted,
            ..refused(IMAGE_ARCHIVE_LIMIT, ADDRESS)
        },
        ImageError::NotFound => DriverError {
            class: DriverErrorClass::NotFound,
            message: "No image of this digest is a record of this subject.".to_owned(),
            ..refused(IMAGE_NOT_FOUND, ADDRESS)
        },
        ImageError::InUse => DriverError {
            class: DriverErrorClass::Conflict,
            message: "A live run holds the image.".to_owned(),
            ..refused(IMAGE_IN_USE, ADDRESS)
        },
        error @ (ImageError::StoreInvalid { .. } | ImageError::Io { .. }) => {
            DriverError::failed(error.code(), message)
        }
    }
}

impl Uploads {
    /// Starts the upload `key` of `kind` in a fresh staging directory of `store`; an OCI image
    /// only where `oci`, the `image.oci` fact, was proved.
    pub(crate) fn begin(
        &self,
        store: Option<&ImageStore>,
        oci: bool,
        key: &str,
        kind: ImageKind,
    ) -> Result<(), DriverError> {
        let store = store.ok_or_else(unserved)?;
        if kind == ImageKind::Oci && !oci {
            let row = substrate_wire::image_refusal(IMAGE_OCI_UNSERVED)
                .expect("the wire crate publishes the row");
            return Err(DriverError::unserved(
                IMAGE_OCI_UNSERVED,
                row.message.unwrap_or(IMAGE_OCI_UNSERVED),
                "kind",
            ));
        }
        let mut open = self.open.lock();
        if open.contains_key(key) {
            return Err(DriverError {
                class: DriverErrorClass::Conflict,
                code: IMAGE_CHUNK_OUT_OF_ORDER,
                message: "An upload of this key is already in progress.".to_owned(),
                address: Some(ADDRESS.to_owned()),
                retriable: false,
            });
        }
        if open.len() >= MAX_IMAGE_UPLOADS {
            return Err(DriverError {
                retriable: true,
                ..DriverError::exhausted(
                    IMAGE_LIMIT,
                    "The host already receives the most images it receives at once.",
                    ADDRESS,
                )
            });
        }
        let upload = store.upload_kind(kind).map_err(driver_error)?;
        open.insert(key.to_owned(), Arc::new(Mutex::new(upload)));
        Ok(())
    }

    /// Appends `bytes` at `offset` to the blob `blob` of the upload `key`, `None` its own,
    /// answering the bytes of every blob received.
    pub(crate) fn append(
        &self,
        key: &str,
        blob: Option<&str>,
        offset: u64,
        bytes: &[u8],
    ) -> Result<u64, DriverError> {
        let upload = self
            .open
            .lock()
            .get(key)
            .cloned()
            .ok_or_else(unknown_upload)?;
        let mut upload = upload.lock();
        match upload.append_blob(blob, offset, bytes) {
            Ok(received) => Ok(received),
            // Refused before any byte was staged: the upload is kept as it is.
            Err(ImageError::ChunkOutOfOrder { .. }) => Err(DriverError {
                class: DriverErrorClass::Conflict,
                code: IMAGE_CHUNK_OUT_OF_ORDER,
                message: "A chunk is appended only at the offset of the bytes its blob \
                          received."
                    .to_owned(),
                address: Some("offset".to_owned()),
                retriable: false,
            }),
            Err(error @ (ImageError::LayersExceeded { .. } | ImageError::DigestInvalid)) => {
                Err(DriverError {
                    address: Some("blob".to_owned()),
                    ..driver_error(error)
                })
            }
            Err(error) => {
                // A failed append ends the upload: the staging files no longer hold what the
                // digests cover.
                drop(upload);
                self.open.lock().remove(key);
                Err(driver_error(error))
            }
        }
    }

    /// Ends the upload `key` and completes it against `digest` and `size_bytes`: on every answer
    /// the staging directory is gone.
    pub(crate) fn complete(
        &self,
        key: &str,
        digest: &str,
        size_bytes: u64,
    ) -> Result<ImageUnpacked, DriverError> {
        let upload = self.open.lock().remove(key).ok_or_else(unknown_upload)?;
        let upload = Arc::try_unwrap(upload)
            .map_err(|_| {
                DriverError::failed(
                    "image.store-failed",
                    "The upload is still being appended to.",
                )
            })?
            .into_inner();
        let tree = upload.complete(digest, size_bytes).map_err(driver_error)?;
        Ok(ImageUnpacked {
            digest: tree.digest,
            entries: tree.unpacked.map(|summary| summary.entries),
            unpacked_bytes: tree.unpacked.map(|summary| summary.unpacked_bytes),
        })
    }

    /// Ends the upload `key` without completing it; nothing of it stays.
    pub(crate) fn abort(&self, key: &str) {
        self.open.lock().remove(key);
    }
}

/// Removes the tree of `digest`; a tree that is not there is already gone.
pub(crate) fn delete(store: Option<&ImageStore>, digest: &str) -> Result<(), DriverError> {
    let store = store.ok_or_else(unserved)?;
    match store.delete(digest) {
        Ok(()) | Err(ImageError::NotFound) => Ok(()),
        Err(error) => Err(driver_error(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::test_archive::{Tar, digest as digest_of};

    fn store() -> (tempfile::TempDir, ImageStore) {
        let directory = tempfile::tempdir().expect("directory");
        let root = directory.path().join("store");
        std::fs::create_dir(&root).expect("store");
        std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .expect("mode");
        let store =
            ImageStore::open(&root, crate::image::ImageLimits::default()).expect("store opens");
        (directory, store)
    }

    fn archive() -> Vec<u8> {
        Tar::default()
            .directory("etc", 0o755)
            .file("etc/os-release", 0o644, b"ID=test\n")
            .gzip()
    }

    #[test]
    fn chunks_in_order_complete_to_the_digest_and_the_upload_is_gone() {
        let (_directory, store) = store();
        let uploads = Uploads::default();
        let bytes = archive();
        let digest = digest_of(&bytes);
        uploads
            .begin(Some(&store), false, "u1", ImageKind::Archive)
            .expect("begin");
        let (first, second) = bytes.split_at(bytes.len() / 2);
        assert_eq!(
            uploads.append("u1", None, 0, first).expect("first"),
            first.len() as u64
        );
        let error = uploads
            .append("u1", None, 0, second)
            .expect_err("out of order");
        assert_eq!(error.code, IMAGE_CHUNK_OUT_OF_ORDER);
        assert_eq!(error.class, DriverErrorClass::Conflict);
        uploads
            .append("u1", None, first.len() as u64, second)
            .expect("second");
        let unpacked = uploads
            .complete("u1", &digest, bytes.len() as u64)
            .expect("complete");
        assert_eq!(unpacked.digest, digest);
        assert_eq!(unpacked.entries, Some(2));
        assert!(store.contains(&digest).expect("contains"));
        assert_eq!(
            uploads.append("u1", None, 0, b"x").expect_err("gone").code,
            IMAGE_NOT_FOUND
        );
        delete(Some(&store), &digest).expect("delete");
        delete(Some(&store), &digest).expect("a second delete finds it gone");
        assert!(!store.contains(&digest).expect("contains"));
    }

    #[test]
    fn a_digest_mismatch_names_the_observed_digest_and_leaves_no_tree() {
        let (_directory, store) = store();
        let uploads = Uploads::default();
        let bytes = archive();
        let named = format!("sha256:{}", "0".repeat(64));
        uploads
            .begin(Some(&store), false, "u2", ImageKind::Archive)
            .expect("begin");
        uploads.append("u2", None, 0, &bytes).expect("append");
        let error = uploads
            .complete("u2", &named, bytes.len() as u64)
            .expect_err("mismatch");
        assert_eq!(error.code, IMAGE_DIGEST_MISMATCH);
        assert!(
            error.message.contains(&digest_of(&bytes)),
            "{}",
            error.message
        );
        assert!(!store.contains(&digest_of(&bytes)).expect("contains"));
        assert!(!store.contains(&named).expect("contains"));
    }

    #[test]
    fn without_a_store_every_upload_is_unserved() {
        let uploads = Uploads::default();
        let error = uploads
            .begin(None, false, "u3", ImageKind::Archive)
            .expect_err("unserved");
        assert_eq!(error.code, IMAGE_ARCHIVE_UNSERVED);
        assert_eq!(error.class, DriverErrorClass::Unserved);
        assert_eq!(
            delete(None, &format!("sha256:{}", "a".repeat(64)))
                .expect_err("unserved")
                .code,
            IMAGE_ARCHIVE_UNSERVED
        );
    }

    #[test]
    fn each_store_answer_has_the_class_of_its_code() {
        for (error, class, code) in [
            (
                ImageError::DigestInvalid,
                DriverErrorClass::Refused,
                IMAGE_DIGEST_INVALID,
            ),
            (
                ImageError::SizeMismatch {
                    expected: 2,
                    received: 1,
                    blob: None,
                },
                DriverErrorClass::Refused,
                IMAGE_SIZE_MISMATCH,
            ),
            (
                ImageError::ArchiveLimit {
                    bound: crate::image::ImageBound::Entries,
                    limit: 1,
                },
                DriverErrorClass::Exhausted,
                IMAGE_ARCHIVE_LIMIT,
            ),
            (
                ImageError::NotFound,
                DriverErrorClass::NotFound,
                IMAGE_NOT_FOUND,
            ),
            (ImageError::InUse, DriverErrorClass::Conflict, IMAGE_IN_USE),
            (
                ImageError::IndexUnserved,
                DriverErrorClass::Refused,
                IMAGE_INDEX_UNSERVED,
            ),
            (
                ImageError::LayersExceeded {
                    reason: "129".to_owned(),
                },
                DriverErrorClass::Refused,
                IMAGE_LAYERS_EXCEEDED,
            ),
            (
                ImageError::LayerMediaTypeUnserved {
                    layer: format!("sha256:{}", "a".repeat(64)),
                    media_type: "zstd".to_owned(),
                },
                DriverErrorClass::Refused,
                IMAGE_LAYER_MEDIA_TYPE_UNSERVED,
            ),
            (
                ImageError::ChunkOutOfOrder {
                    offset: 1,
                    received: 0,
                },
                DriverErrorClass::Conflict,
                IMAGE_CHUNK_OUT_OF_ORDER,
            ),
        ] {
            let mapped = driver_error(error);
            assert_eq!((mapped.class, mapped.code), (class, code));
            assert!(!mapped.retriable, "{code}");
            let row = substrate_wire::image_refusal(code).expect("a published row");
            assert_eq!(row.code, code);
        }
        // An index is refused with its row's fixed message, as the daemon answers it.
        let row = substrate_wire::image_refusal(IMAGE_INDEX_UNSERVED).expect("a published row");
        assert_eq!(
            Some(driver_error(ImageError::IndexUnserved).message.as_str()),
            row.message
        );
    }

    #[test]
    fn an_oci_upload_is_unserved_where_the_fact_was_not_proved() {
        let (_directory, store) = store();
        let uploads = Uploads::default();
        let error = uploads
            .begin(Some(&store), false, "u4", ImageKind::Oci)
            .expect_err("unserved");
        assert_eq!(error.code, IMAGE_OCI_UNSERVED);
        assert_eq!(error.class, DriverErrorClass::Unserved);
        uploads
            .begin(Some(&store), true, "u4", ImageKind::Oci)
            .expect("begin");
        let other = format!("sha256:{}", "b".repeat(64));
        uploads
            .append("u4", Some(&other), 0, b"x")
            .expect("a blob opens");
        let error = uploads
            .append("u4", Some(&other), 0, b"x")
            .expect_err("offset 0 again");
        assert_eq!(error.code, IMAGE_CHUNK_OUT_OF_ORDER);
        assert_eq!(
            uploads.append("u4", Some(&other), 1, b"y").expect("kept"),
            2,
            "an out-of-order chunk keeps the upload"
        );
    }
}
