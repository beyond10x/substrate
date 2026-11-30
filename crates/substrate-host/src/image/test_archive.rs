//! A tar writer for the unpacker's tests: ustar headers, pax records and GNU long names, built in
//! memory, so no test reads an archive from anywhere else.

use std::io::Write as _;

use sha2::{Digest as _, Sha256};

#[derive(Default)]
pub(crate) struct Tar {
    bytes: Vec<u8>,
}

/// One header's fields.
pub(crate) struct Header<'a> {
    pub name: &'a [u8],
    pub flag: u8,
    pub mode: u32,
    pub size: u64,
    pub link: &'a [u8],
    pub gnu: bool,
}

impl<'a> Header<'a> {
    pub(crate) fn new(name: &'a [u8], flag: u8) -> Self {
        Self {
            name,
            flag,
            mode: 0o644,
            size: 0,
            link: b"",
            gnu: false,
        }
    }
}

impl Tar {
    pub(crate) fn header(&mut self, header: &Header<'_>) -> &mut Self {
        let mut block = [0_u8; 512];
        let name_length = header.name.len().min(100);
        block[..name_length].copy_from_slice(&header.name[..name_length]);
        write_octal(&mut block[100..108], u64::from(header.mode));
        write_octal(&mut block[108..116], 0);
        write_octal(&mut block[116..124], 0);
        write_octal(&mut block[124..136], header.size);
        write_octal(&mut block[136..148], 0);
        block[156] = header.flag;
        let link_length = header.link.len().min(100);
        block[157..157 + link_length].copy_from_slice(&header.link[..link_length]);
        if header.gnu {
            block[257..265].copy_from_slice(b"ustar  \0");
        } else {
            block[257..263].copy_from_slice(b"ustar\0");
            block[263..265].copy_from_slice(b"00");
        }
        block[148..156].copy_from_slice(b"        ");
        let sum: u64 = block.iter().map(|&byte| u64::from(byte)).sum();
        write_octal(&mut block[148..155], sum);
        block[155] = b' ';
        self.bytes.extend_from_slice(&block);
        self
    }

    pub(crate) fn data(&mut self, data: &[u8]) -> &mut Self {
        self.bytes.extend_from_slice(data);
        let padding = (512 - data.len() % 512) % 512;
        self.bytes.extend(std::iter::repeat_n(0, padding));
        self
    }

    pub(crate) fn file(&mut self, name: &str, mode: u32, data: &[u8]) -> &mut Self {
        self.header(&Header {
            mode,
            size: data.len() as u64,
            ..Header::new(name.as_bytes(), b'0')
        })
        .data(data)
    }

    pub(crate) fn directory(&mut self, name: &str, mode: u32) -> &mut Self {
        self.header(&Header {
            mode,
            ..Header::new(name.as_bytes(), b'5')
        })
    }

    /// A symbolic link `name` to `target`. A target over the ustar field's 100 bytes is carried
    /// whole by a pax `linkpath` record before the header.
    pub(crate) fn symlink(&mut self, name: &str, target: &str) -> &mut Self {
        self.long_link(target);
        self.header(&Header {
            mode: 0o777,
            link: target.as_bytes(),
            ..Header::new(name.as_bytes(), b'2')
        })
    }

    /// A hard link `name` to `target`, a target over 100 bytes carried as `symlink` carries it.
    pub(crate) fn hard_link(&mut self, name: &str, target: &str) -> &mut Self {
        self.long_link(target);
        self.header(&Header {
            link: target.as_bytes(),
            ..Header::new(name.as_bytes(), b'1')
        })
    }

    /// A pax `linkpath` record for a target the 100-byte ustar field cannot hold.
    fn long_link(&mut self, target: &str) {
        if target.len() > 100 {
            self.pax(&[("linkpath", target.as_bytes())]);
        }
    }

    pub(crate) fn special(&mut self, name: &str, flag: u8) -> &mut Self {
        self.header(&Header::new(name.as_bytes(), flag))
    }

    /// A pax extended header holding `records`, each `key=value`.
    pub(crate) fn pax(&mut self, records: &[(&str, &[u8])]) -> &mut Self {
        let mut data = Vec::new();
        for (key, value) in records {
            let body = key.len() + value.len() + 3;
            let mut length = body + 1;
            while length.to_string().len() + body != length {
                length += 1;
            }
            write!(data, "{length} {key}=").expect("in memory");
            data.extend_from_slice(value);
            data.push(b'\n');
        }
        self.header(&Header {
            size: data.len() as u64,
            ..Header::new(b"././@PaxHeader", b'x')
        })
        .data(&data)
    }

    /// A GNU long-name (`L`) or long-link (`K`) entry holding `text`.
    pub(crate) fn gnu_long(&mut self, flag: u8, text: &[u8]) -> &mut Self {
        let mut data = text.to_vec();
        data.push(0);
        self.header(&Header {
            size: data.len() as u64,
            gnu: true,
            ..Header::new(b"././@LongLink", flag)
        })
        .data(&data)
    }

    /// The archive's bytes with its two end blocks and a record's zero padding.
    pub(crate) fn finish(&self) -> Vec<u8> {
        let mut bytes = self.bytes.clone();
        bytes.extend(std::iter::repeat_n(0, 1024));
        let padding = (10_240 - bytes.len() % 10_240) % 10_240;
        bytes.extend(std::iter::repeat_n(0, padding));
        bytes
    }

    /// [`Self::finish`], gzip-compressed.
    pub(crate) fn gzip(&self) -> Vec<u8> {
        gzip(&self.finish())
    }
}

pub(crate) fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(bytes).expect("in memory");
    encoder.finish().expect("in memory")
}

/// The media type of a gzip-compressed OCI layer.
pub(crate) const GZIP_LAYER: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
/// The media type of an uncompressed OCI layer.
pub(crate) const TAR_LAYER: &str = "application/vnd.oci.image.layer.v1.tar";

/// An OCI image built in memory: its manifest names its config and its layers, each by the
/// sha256 and size of its bytes.
pub(crate) struct OciImage {
    pub manifest: Vec<u8>,
    pub config: Vec<u8>,
    /// Each layer's media type and bytes, in manifest order.
    pub layers: Vec<(String, Vec<u8>)>,
}

impl OciImage {
    /// An image of `layers`, each a media type and its bytes, and a config of one numeric user.
    pub(crate) fn new(layers: Vec<(&str, Vec<u8>)>) -> Self {
        let config = br#"{"architecture":"amd64","os":"linux","config":{"User":"0"}}"#.to_vec();
        let layers: Vec<(String, Vec<u8>)> = layers
            .into_iter()
            .map(|(media_type, bytes)| (media_type.to_owned(), bytes))
            .collect();
        let manifest = manifest(&config, &layers);
        Self {
            manifest,
            config,
            layers,
        }
    }

    /// The image's name: the digest of its manifest.
    pub(crate) fn digest(&self) -> String {
        digest(&self.manifest)
    }

    /// The blobs a client sends beside the manifest, each once: the config, then the layers.
    pub(crate) fn blobs(&self) -> Vec<(String, Vec<u8>)> {
        let mut blobs: Vec<(String, Vec<u8>)> = Vec::new();
        for bytes in std::iter::once(&self.config).chain(self.layers.iter().map(|layer| &layer.1)) {
            let name = digest(bytes);
            if !blobs.iter().any(|(seen, _)| *seen == name) {
                blobs.push((name, bytes.clone()));
            }
        }
        blobs
    }

    /// The bytes of the manifest and every blob, summed: the create's `size_bytes`.
    pub(crate) fn size(&self) -> u64 {
        self.manifest.len() as u64
            + self
                .blobs()
                .iter()
                .map(|(_, bytes)| bytes.len() as u64)
                .sum::<u64>()
    }
}

/// An OCI image manifest naming `config` and `layers` by digest and size.
pub(crate) fn manifest(config: &[u8], layers: &[(String, Vec<u8>)]) -> Vec<u8> {
    let layers: Vec<serde_json::Value> = layers
        .iter()
        .map(|(media_type, bytes)| {
            serde_json::json!({
                "mediaType": media_type,
                "digest": digest(bytes),
                "size": bytes.len(),
            })
        })
        .collect();
    serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": digest(config),
            "size": config.len(),
        },
        "layers": layers,
    }))
    .expect("in memory")
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn write_octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let text = format!("{value:0width$o}");
    field[..width].copy_from_slice(text.as_bytes());
    field[width] = 0;
}
