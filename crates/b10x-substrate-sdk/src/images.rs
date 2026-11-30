//! The image client (ADR 0055, ADR 0059): a tar archive or the blobs of an OCI image layout
//! directory sent through the chunked upload, and a read and a delete of a record by digest.

use std::path::Path;

use base64::Engine as _;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::{Client, SdkError};

/// The bytes one chunk carries: the wire's bound, [`substrate_wire::MAX_IMAGE_CHUNK_BYTES`].
const CHUNK_BYTES: usize = 1024 * 1024;
const _: () = assert!(CHUNK_BYTES as u64 == substrate_wire::MAX_IMAGE_CHUNK_BYTES);

/// The media types of an index or a manifest list, which a layout's `index.json` may name.
const INDEX_MEDIA_TYPES: [&str; 2] = [
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
];

fn protocol(message: impl Into<String>) -> SdkError {
    SdkError::Protocol(message.into())
}

/// `digest`, held to the wire's form before it is placed in a path or a file name.
fn image_digest(digest: &str) -> Result<&str, SdkError> {
    if substrate_wire::valid_image_digest(digest) {
        Ok(digest)
    } else {
        Err(protocol(format!(
            "{digest:?} is not `sha256:` and 64 lower-case hex digits"
        )))
    }
}

/// The blob `digest` of the layout at `layout`: `blobs/sha256/<hex>`.
fn read_blob(layout: &Path, digest: &str) -> Result<Vec<u8>, SdkError> {
    let hex = image_digest(digest)?.trim_start_matches(substrate_wire::IMAGE_DIGEST_PREFIX);
    let path = layout.join("blobs").join("sha256").join(hex);
    std::fs::read(&path)
        .map_err(|error| protocol(format!("the layout's blob {digest} is unreadable: {error}")))
}

/// The digest a descriptor names, held to the wire's form.
fn descriptor_digest<'a>(descriptor: &'a Value, what: &str) -> Result<&'a str, SdkError> {
    descriptor
        .get("digest")
        .and_then(Value::as_str)
        .ok_or_else(|| protocol(format!("the {what} descriptor names no digest")))
        .and_then(image_digest)
}

impl Client {
    /// Uploads a root filesystem archive (ADR 0055): a tar, gzip-compressed or not, named by the
    /// sha256 of its bytes. It creates the record, sends the bytes in chunks of at most
    /// [`substrate_wire::MAX_IMAGE_CHUNK_BYTES`] and completes it; the answer is the `available`
    /// record. Each step is a mutation under an operation id of its own.
    pub async fn upload_image_archive(
        &self,
        archive: &[u8],
    ) -> Result<substrate_wire::Image, SdkError> {
        let digest = format!(
            "{}{}",
            substrate_wire::IMAGE_DIGEST_PREFIX,
            hex(&Sha256::digest(archive))
        );
        self.create_image(&digest, archive.len(), None).await?;
        self.send_blob(&digest, None, archive).await?;
        self.complete_image(&digest).await
    }

    /// Uploads the OCI image of a layout directory (ADR 0059): the one manifest its `index.json`
    /// names, then the config, then the layers in manifest order, each a blob of
    /// `blobs/sha256/<hex>` sent under its own digest. The record is named by the digest of the
    /// manifest; the answer of the complete is the `available` record.
    ///
    /// # Errors
    ///
    /// [`SdkError::Protocol`] before anything is sent for a layout whose `index.json` does not
    /// name exactly one manifest, whose manifest is an index, or one of whose blobs is unreadable
    /// or not named by an image digest; the daemon's refusals otherwise, `image.oci-unserved`
    /// where it did not prove the `image.oci` fact.
    pub async fn upload_oci_layout(
        &self,
        layout: impl AsRef<Path>,
    ) -> Result<substrate_wire::Image, SdkError> {
        let layout = layout.as_ref();
        let index = std::fs::read(layout.join("index.json"))
            .map_err(|error| protocol(format!("the layout's index.json is unreadable: {error}")))?;
        let index: Value = serde_json::from_slice(&index)
            .map_err(|error| protocol(format!("the layout's index.json is not JSON: {error}")))?;
        let manifests = index
            .get("manifests")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let [descriptor] = manifests else {
            return Err(protocol(format!(
                "the layout's index.json names {} manifests; an upload takes one",
                manifests.len()
            )));
        };
        if descriptor
            .get("mediaType")
            .and_then(Value::as_str)
            .is_some_and(|media_type| INDEX_MEDIA_TYPES.contains(&media_type))
        {
            return Err(protocol(
                "the layout's index.json names an index; name the manifest of one platform",
            ));
        }
        let digest = descriptor_digest(descriptor, "manifest")?.to_owned();
        let manifest = read_blob(layout, &digest)?;
        let parsed: Value = serde_json::from_slice(&manifest)
            .map_err(|error| protocol(format!("the manifest is not JSON: {error}")))?;
        let mut blobs: Vec<(String, Vec<u8>)> = Vec::new();
        let config = std::iter::once(parsed.get("config").unwrap_or(&Value::Null));
        let layers = parsed
            .get("layers")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for descriptor in config.chain(layers) {
            let blob = descriptor_digest(descriptor, "config or layer")?;
            if blob != digest && blobs.iter().all(|(named, _)| named != blob) {
                blobs.push((blob.to_owned(), read_blob(layout, blob)?));
            }
        }
        let size = manifest.len() + blobs.iter().map(|(_, bytes)| bytes.len()).sum::<usize>();
        self.create_image(&digest, size, Some(substrate_wire::ImageKind::Oci))
            .await?;
        self.send_blob(&digest, None, &manifest).await?;
        for (blob, bytes) in &blobs {
            self.send_blob(&digest, Some(blob), bytes).await?;
        }
        self.complete_image(&digest).await
    }

    /// The subject's record of `digest`: `receiving` or `available`.
    pub async fn get_image(
        &self,
        digest: impl AsRef<str>,
    ) -> Result<substrate_wire::Image, SdkError> {
        let digest = image_digest(digest.as_ref())?;
        self.get(&format!("/v1/images/{digest}")).await
    }

    /// Deletes the subject's record of `digest`; a receiving record's upload goes with it, and an
    /// available one is `image.in-use` while a run holds its tree.
    pub async fn delete_image(
        &self,
        digest: impl AsRef<str>,
        operation_id: Option<String>,
    ) -> Result<bool, SdkError> {
        let digest = image_digest(digest.as_ref())?;
        let (_, absent): (_, substrate_wire::ImageAbsence) = self
            .mutation(
                "DELETE",
                &format!("/v1/images/{digest}"),
                &substrate_wire::EmptyInput {},
                operation_id,
            )
            .await?;
        Ok(absent.absent)
    }

    async fn create_image(
        &self,
        digest: &str,
        size: usize,
        kind: Option<substrate_wire::ImageKind>,
    ) -> Result<substrate_wire::Image, SdkError> {
        let input = substrate_wire::ImageCreateInput {
            digest: image_digest(digest)?.to_owned(),
            size_bytes: u64::try_from(size).map_err(|_| protocol("the image is too large"))?,
            kind,
        };
        let (_, image) = self.mutation("POST", "/v1/images", &input, None).await?;
        Ok(image)
    }

    /// Sends `bytes` as `blob` of the record `digest`, in chunks at that blob's offsets.
    async fn send_blob(
        &self,
        digest: &str,
        blob: Option<&str>,
        bytes: &[u8],
    ) -> Result<(), SdkError> {
        for (index, chunk) in bytes.chunks(CHUNK_BYTES).enumerate() {
            let input = substrate_wire::ImageChunkInput {
                offset: (index * CHUNK_BYTES) as u64,
                content: base64::engine::general_purpose::STANDARD.encode(chunk),
                blob: blob.map(str::to_owned),
            };
            let (_, _): (_, substrate_wire::ImageChunkResult) = self
                .mutation("POST", &format!("/v1/images/{digest}/chunks"), &input, None)
                .await?;
        }
        Ok(())
    }

    async fn complete_image(&self, digest: &str) -> Result<substrate_wire::Image, SdkError> {
        let (_, image) = self
            .mutation(
                "POST",
                &format!("/v1/images/{digest}/complete"),
                &substrate_wire::EmptyInput {},
                None,
            )
            .await?;
        Ok(image)
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digest_of_another_form_is_refused_before_it_names_a_file() {
        let layout = Path::new("/nonexistent-layout");
        for digest in ["sha256:../../etc/passwd", "sha256:ABC", "md5:00"] {
            assert!(
                matches!(read_blob(layout, digest), Err(SdkError::Protocol(message)) if message.contains("is not `sha256:`")),
                "{digest}"
            );
        }
    }

    #[test]
    fn the_archive_digest_is_lower_case_hex_of_its_sha256() {
        assert_eq!(
            hex(&Sha256::digest(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
