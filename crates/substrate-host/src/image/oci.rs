//! OCI images (ADR 0059 decisions 2 to 4 and 9): the manifest and the config an upload's blobs
//! are read by, and the throwaway image that proves the `image.oci` fact.
//!
//! An OCI image is named by the digest of its manifest, an OCI image manifest or a Docker image
//! manifest version 2 schema 2. An index or a manifest list is `image.index-unserved`; more than
//! [`substrate_wire::MAX_IMAGE_LAYERS`] layers is `image.layers-exceeded`, read before any layer;
//! a layer that is neither `tar` nor `tar+gzip` is `image.layer-media-type-unserved`. The
//! manifest and the config are parsed only after the store compared each with its digest, and
//! the config is read as a JSON object and nothing more: this slice takes no member of it.

use std::ffi::CString;
use std::os::fd::AsFd as _;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::Path;

use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::{ImageError, ImageKind, ImageLimits, ImageStore, digest_hex, view};

/// The longest manifest an upload's complete reads, in bytes: 128 layer descriptors take a few
/// tens of KiB.
pub(super) const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
/// The longest config an upload's complete reads, in bytes.
pub(super) const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

/// The media types of a manifest the store reads.
const MANIFEST_MEDIA_TYPES: [&str; 2] = [
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v2+json",
];
/// The media types of an index or a manifest list, which are refused by name.
const INDEX_MEDIA_TYPES: [&str; 2] = [
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
];

/// The layer media types the store applies, each with whether it is gzip-compressed.
pub(super) const LAYER_MEDIA_TYPES: [(&str, bool); 6] = [
    ("application/vnd.oci.image.layer.v1.tar", false),
    ("application/vnd.oci.image.layer.v1.tar+gzip", true),
    (
        "application/vnd.oci.image.layer.nondistributable.v1.tar",
        false,
    ),
    (
        "application/vnd.oci.image.layer.nondistributable.v1.tar+gzip",
        true,
    ),
    ("application/vnd.docker.image.rootfs.diff.tar.gzip", true),
    (
        "application/vnd.docker.image.rootfs.foreign.diff.tar.gzip",
        true,
    ),
];

/// A content descriptor: a blob by its digest and size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Descriptor {
    /// `sha256:<hex>`.
    pub digest: String,
    /// The 64 hex digits of `digest`.
    pub hex: String,
    pub size: u64,
}

/// A layer of the manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Layer {
    pub descriptor: Descriptor,
    pub gzip: bool,
}

/// What the store reads of a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Manifest {
    pub config: Descriptor,
    /// In the order they are applied.
    pub layers: Vec<Layer>,
}

fn invalid(reason: &str) -> ImageError {
    ImageError::invalid(format!("the manifest {reason}"))
}

/// Reads a manifest whose bytes the store compared with its digest.
///
/// # Errors
///
/// [`ImageError::IndexUnserved`] for an index or a manifest list; [`ImageError::LayersExceeded`]
/// past [`substrate_wire::MAX_IMAGE_LAYERS`] layers, before any layer is read;
/// [`ImageError::LayerMediaTypeUnserved`] for a layer of another media type; and
/// [`ImageError::ArchiveInvalid`] for anything else that is not such a manifest.
pub(super) fn parse_manifest(bytes: &[u8]) -> Result<Manifest, ImageError> {
    let manifest: Value =
        serde_json::from_slice(bytes).map_err(|_| invalid("is not a JSON document"))?;
    let Value::Object(manifest) = manifest else {
        return Err(invalid("is not a JSON object"));
    };
    let media_type = manifest.get("mediaType");
    if manifest.contains_key("manifests")
        || media_type
            .and_then(Value::as_str)
            .is_some_and(|media_type| INDEX_MEDIA_TYPES.contains(&media_type))
    {
        return Err(ImageError::IndexUnserved);
    }
    if manifest.get("schemaVersion").and_then(Value::as_u64) != Some(2) {
        return Err(invalid("does not state schemaVersion 2"));
    }
    if let Some(media_type) = media_type
        && !media_type
            .as_str()
            .is_some_and(|media_type| MANIFEST_MEDIA_TYPES.contains(&media_type))
    {
        return Err(invalid(
            "is neither an OCI image manifest nor a Docker image manifest version 2 schema 2",
        ));
    }
    let Some(layers) = manifest.get("layers").and_then(Value::as_array) else {
        return Err(invalid("states no layers"));
    };
    let count = layers.len() as u64;
    if count > substrate_wire::MAX_IMAGE_LAYERS {
        return Err(ImageError::LayersExceeded {
            reason: format!(
                "the manifest names {count} layers, more than MAX_IMAGE_LAYERS ({})",
                substrate_wire::MAX_IMAGE_LAYERS
            ),
        });
    }
    let config = descriptor(manifest.get("config"), "config")?;
    let layers = layers
        .iter()
        .map(|layer| {
            let descriptor = descriptor(Some(layer), "a layer")?;
            let Some(media_type) = layer.get("mediaType").and_then(Value::as_str) else {
                return Err(invalid("names a layer without a media type"));
            };
            let Some((_, gzip)) = LAYER_MEDIA_TYPES
                .iter()
                .find(|(served, _)| *served == media_type)
            else {
                return Err(ImageError::LayerMediaTypeUnserved {
                    layer: descriptor.digest,
                    media_type: media_type.to_owned(),
                });
            };
            Ok(Layer {
                descriptor,
                gzip: *gzip,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Manifest { config, layers })
}

fn descriptor(value: Option<&Value>, what: &str) -> Result<Descriptor, ImageError> {
    let refused = || invalid(&format!("names {what} without a sha256 digest and a size"));
    let value = value.ok_or_else(refused)?;
    let digest = value
        .get("digest")
        .and_then(Value::as_str)
        .ok_or_else(refused)?;
    let hex = digest_hex(digest).map_err(|_| refused())?.to_owned();
    let size = value
        .get("size")
        .and_then(Value::as_u64)
        .ok_or_else(refused)?;
    Ok(Descriptor {
        digest: digest.to_owned(),
        hex,
        size,
    })
}

/// Reads a config whose bytes the store compared with its descriptor.
///
/// # Errors
///
/// [`ImageError::ArchiveInvalid`] for a config that is not a JSON object.
pub(super) fn check_config(bytes: &[u8]) -> Result<(), ImageError> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(_)) => Ok(()),
        _ => Err(ImageError::invalid("the config is not a JSON object")),
    }
}

/// The bytes the probe image's `/etc/hosts` holds, which its program writes out.
const PROBE_HOSTS: &[u8] = b"image-oci-tree\n";

/// One entry of the probe image's layers: its path, tar type flag, mode, data and link target.
type ProbeEntry<'a> = (&'a str, u8, u32, &'a [u8], &'a str);

/// A ustar archive of `entries`, with its two end blocks.
fn probe_tar(entries: &[ProbeEntry<'_>]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (name, flag, mode, data, link) in entries {
        let mut block = [0_u8; 512];
        block[..name.len()].copy_from_slice(name.as_bytes());
        octal(&mut block[100..108], u64::from(*mode));
        octal(&mut block[108..116], 0);
        octal(&mut block[116..124], 0);
        octal(&mut block[124..136], data.len() as u64);
        octal(&mut block[136..148], 0);
        block[156] = *flag;
        block[157..157 + link.len()].copy_from_slice(link.as_bytes());
        block[257..263].copy_from_slice(b"ustar\0");
        block[263..265].copy_from_slice(b"00");
        block[148..156].copy_from_slice(b"        ");
        let sum: u64 = block.iter().map(|&byte| u64::from(byte)).sum();
        octal(&mut block[148..155], sum);
        block[155] = b' ';
        bytes.extend_from_slice(&block);
        bytes.extend_from_slice(data);
        bytes.extend(std::iter::repeat_n(0, (512 - data.len() % 512) % 512));
    }
    bytes.extend(std::iter::repeat_n(0, 1024));
    bytes
}

fn octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let text = format!("{value:0width$o}");
    field[..width].copy_from_slice(text.as_bytes());
    field[width] = 0;
}

fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// The probe image: a gzip layer of the probe program, its link and `/etc`, with a file the
/// second, uncompressed layer whites out. Answers its manifest and its other blobs.
fn probe_image(program: &[u8]) -> Option<(Vec<u8>, Vec<Vec<u8>>)> {
    use std::io::Write as _;
    let lower = probe_tar(&[
        ("pdir/", b'5', 0o755, b"", ""),
        ("pdir/probe", b'0', 0o555, program, ""),
        ("sbin", b'2', 0o777, b"", "pdir"),
        ("etc/", b'5', 0o755, b"", ""),
        ("etc/hosts", b'0', 0o444, PROBE_HOSTS, ""),
        ("etc/removed", b'0', 0o444, b"removed\n", ""),
    ]);
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&lower).ok()?;
    let lower = encoder.finish().ok()?;
    let upper = probe_tar(&[("etc/.wh.removed", b'0', 0o444, b"", "")]);
    let config = br#"{"architecture":"amd64","os":"linux","config":{}}"#.to_vec();
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": MANIFEST_MEDIA_TYPES[0],
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": sha256(&config),
            "size": config.len(),
        },
        "layers": [
            {"mediaType": LAYER_MEDIA_TYPES[1].0, "digest": sha256(&lower), "size": lower.len()},
            {"mediaType": LAYER_MEDIA_TYPES[0].0, "digest": sha256(&upper), "size": upper.len()},
        ],
    }))
    .ok()?;
    Some((manifest, vec![config, lower, upper]))
}

/// Proves the `image.oci` fact (ADR 0059 decision 9) in a store of its own in a temporary
/// directory: a throwaway OCI image of two layers is received blob by blob and completed; the
/// file its upper layer whites out is gone from the tree; and the image's own program, run on
/// the tree in one throwaway sandbox of the image view, reads the image's `/etc/hosts` and
/// cannot create a file beside it.
pub(crate) fn mechanism_is_provable(bubblewrap: &Path) -> bool {
    let Some(program) = view::probe_program() else {
        tracing::warn!("image.oci withheld: no probe program for this architecture");
        return false;
    };
    let Some((manifest, blobs)) = probe_image(&program) else {
        return false;
    };
    let Ok(directory) = tempfile::tempdir() else {
        return false;
    };
    let path = directory.path().join("store");
    if std::fs::create_dir(&path).is_err()
        || std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).is_err()
    {
        return false;
    }
    let digest = sha256(&manifest);
    let size = manifest.len() as u64 + blobs.iter().map(|blob| blob.len() as u64).sum::<u64>();
    let received = (|| {
        let store = ImageStore::open(&path, ImageLimits::default())?;
        let mut upload = store.upload_kind(ImageKind::Oci)?;
        upload.append_blob(None, 0, &manifest)?;
        for blob in &blobs {
            upload.append_blob(Some(&sha256(blob)), 0, blob)?;
        }
        upload.complete(&digest, size)?;
        Ok::<_, ImageError>(store)
    })();
    let store = match received {
        Ok(store) => store,
        Err(error) => {
            tracing::warn!(code = error.code(), %error, "image.oci withheld: the probe image did not unpack");
            return false;
        }
    };
    let Ok(hold) = store.hold(&digest) else {
        return false;
    };
    let removed = CString::new("etc/removed").expect("no NUL");
    if nix::sys::stat::fstatat(
        hold.root(),
        removed.as_c_str(),
        nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
    )
    .is_ok()
    {
        tracing::warn!("image.oci withheld: the probe image's whiteout was not applied");
        return false;
    }
    let Ok(view) = view::ImageView::pin(hold.root().as_fd(), view::shadowed_names(false, false))
    else {
        return false;
    };
    let descriptors = view.raw_fds();
    let mut command = view::probe_command(bubblewrap, &view, None);
    // SAFETY: `pre_exec` runs after the fork and calls only async-signal-safe `fcntl`; the vector
    // is built before the fork and only read after it.
    unsafe {
        command.pre_exec(move || crate::process::inherit(&descriptors));
    }
    let output = command.output();
    drop(view);
    let read = output.is_ok_and(|output| output.status.success() && output.stdout == PROBE_HOSTS);
    if !read {
        tracing::warn!("image.oci withheld: the run on the probe image did not read its file");
    }
    read
}

#[cfg(test)]
mod tests {
    use super::{ImageError, parse_manifest};

    fn layer(media_type: &str) -> serde_json::Value {
        serde_json::json!({
            "mediaType": media_type,
            "digest": format!("sha256:{}", "a".repeat(64)),
            "size": 1,
        })
    }

    fn manifest(layers: &[serde_json::Value]) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "config": {"digest": format!("sha256:{}", "b".repeat(64)), "size": 2},
            "layers": layers,
        }))
        .expect("manifest")
    }

    #[test]
    fn a_manifest_names_its_config_and_layers_in_order() {
        let parsed = parse_manifest(&manifest(&[
            layer("application/vnd.oci.image.layer.v1.tar+gzip"),
            layer("application/vnd.docker.image.rootfs.diff.tar.gzip"),
            layer("application/vnd.oci.image.layer.v1.tar"),
        ]))
        .expect("parsed");
        assert_eq!(parsed.config.size, 2);
        assert_eq!(
            parsed
                .layers
                .iter()
                .map(|layer| layer.gzip)
                .collect::<Vec<_>>(),
            [true, true, false]
        );
    }

    #[test]
    fn an_index_many_layers_and_another_media_type_are_refused_by_name() {
        let index = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.docker.distribution.manifest.list.v2+json",
            "manifests": [],
        }))
        .expect("index");
        assert!(matches!(
            parse_manifest(&index),
            Err(ImageError::IndexUnserved)
        ));
        let many = manifest(&(0..129).map(|_| layer("zstd")).collect::<Vec<_>>());
        assert_eq!(
            parse_manifest(&many).expect_err("129").code(),
            "image.layers-exceeded"
        );
        let zstd = manifest(&[layer("application/vnd.oci.image.layer.v1.tar+zstd")]);
        assert_eq!(
            parse_manifest(&zstd).expect_err("zstd").code(),
            "image.layer-media-type-unserved"
        );
        for bad in [
            b"not json".to_vec(),
            b"[]".to_vec(),
            serde_json::to_vec(&serde_json::json!({"schemaVersion": 1, "layers": []}))
                .expect("json"),
            serde_json::to_vec(&serde_json::json!({
                "schemaVersion": 2,
                "config": {"digest": "sha256:short", "size": 2},
                "layers": [],
            }))
            .expect("json"),
        ] {
            assert_eq!(
                parse_manifest(&bad).expect_err("invalid").code(),
                "image.archive-invalid"
            );
        }
    }
}
