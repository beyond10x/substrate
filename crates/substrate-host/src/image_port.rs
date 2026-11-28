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
    IMAGE_DIGEST_INVALID, IMAGE_DIGEST_MISMATCH, IMAGE_ENTRY_REFUSED, IMAGE_IN_USE, IMAGE_LIMIT,
    IMAGE_NOT_FOUND, IMAGE_SIZE_MISMATCH,
};

use crate::image::{ImageError, ImageStore, ImageUpload};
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
        ImageError::SizeMismatch { .. } => refused(IMAGE_SIZE_MISMATCH, "size_bytes"),
        ImageError::DigestMismatch { observed } => DriverError {
            message: substrate_wire::image_digest_mismatch_message(&observed),
            ..refused(IMAGE_DIGEST_MISMATCH, "digest")
        },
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
    /// Starts the upload `key` in a fresh staging directory of `store`.
    pub(crate) fn begin(&self, store: Option<&ImageStore>, key: &str) -> Result<(), DriverError> {
        let store = store.ok_or_else(unserved)?;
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
        let upload = store.upload().map_err(driver_error)?;
        open.insert(key.to_owned(), Arc::new(Mutex::new(upload)));
        Ok(())
    }

    /// Appends `bytes` at `offset` to the upload `key`, answering the bytes received.
    pub(crate) fn append(&self, key: &str, offset: u64, bytes: &[u8]) -> Result<u64, DriverError> {
        let upload = self
            .open
            .lock()
            .get(key)
            .cloned()
            .ok_or_else(unknown_upload)?;
        let mut upload = upload.lock();
        if upload.received_bytes() != offset {
            return Err(DriverError {
                class: DriverErrorClass::Conflict,
                code: IMAGE_CHUNK_OUT_OF_ORDER,
                message: "A chunk is appended only at the offset of the bytes the image \
                          received."
                    .to_owned(),
                address: Some("offset".to_owned()),
                retriable: false,
            });
        }
        let appended = upload.append(bytes);
        if appended.is_err() {
            // A failed append ends the upload: the staging file no longer holds what the digest
            // covers.
            drop(upload);
            self.open.lock().remove(key);
        }
        appended.map_err(driver_error)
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
        uploads.begin(Some(&store), "u1").expect("begin");
        let (first, second) = bytes.split_at(bytes.len() / 2);
        assert_eq!(
            uploads.append("u1", 0, first).expect("first"),
            first.len() as u64
        );
        let error = uploads.append("u1", 0, second).expect_err("out of order");
        assert_eq!(error.code, IMAGE_CHUNK_OUT_OF_ORDER);
        assert_eq!(error.class, DriverErrorClass::Conflict);
        uploads
            .append("u1", first.len() as u64, second)
            .expect("second");
        let unpacked = uploads
            .complete("u1", &digest, bytes.len() as u64)
            .expect("complete");
        assert_eq!(unpacked.digest, digest);
        assert_eq!(unpacked.entries, Some(2));
        assert!(store.contains(&digest).expect("contains"));
        assert_eq!(
            uploads.append("u1", 0, b"x").expect_err("gone").code,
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
        uploads.begin(Some(&store), "u2").expect("begin");
        uploads.append("u2", 0, &bytes).expect("append");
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
        let error = uploads.begin(None, "u3").expect_err("unserved");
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
        ] {
            let mapped = driver_error(error);
            assert_eq!((mapped.class, mapped.code), (class, code));
            assert!(!mapped.retriable, "{code}");
            let row = substrate_wire::image_refusal(code).expect("a published row");
            assert_eq!(row.code, code);
        }
    }
}
