---
format: aep.planning-md/3
id: story:oci-image-received-as-blobs-by-digest
kind: story
status: draft
title: An OCI image is received as blobs by digest and unpacked into one read-only tree
summary: Manifest, config and layers by sha256 through the chunked upload; layers and whiteouts applied into one tree per manifest digest; present, absent or digest-mismatch; fact image.oci.
owner: substrate
relations:
- decomposes: epic:oci-image-runs-rootless-on-the-host-driver
- depends_on: story:root-filesystem-from-a-digest-named-archive
- informed_by: story:docker-image-backed-workload-slice
revision: 1
---
# Story: an OCI image is received as blobs by digest and unpacked into one read-only tree

## Where the requirement comes from

Item 1 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
stories `container-runtime-adapter`, outcome "the `images` adapter of kind `Image`", and
`ports-node-images-local`): over the wire, a caller hands Substrate an OCI image by digest,
Substrate verifies the digests, unpacks the layers into a root filesystem it owns, and answers
present, absent or digest-mismatch. The stakeholder is the session that maintains `weft`.
Decided by `architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver`,
decisions 2 to 4 and 9.

## Found

- An image is the sha256 of a gzip tar and nothing else
  (`crates/substrate-host/src/image.rs:3`;
  `adr/0055-the-daemon-unpacks-a-root-filesystem-from-a-sha256-named-archive.md:47`). ADR 0055
  decision 9 keeps OCI images unserved (`:184`).
- The chunked upload, the digest-first order and the unpack rules exist for one archive
  (`crates/substrate-host/src/image/store.rs`, `unpack.rs`, `tar.rs`; routes in
  `crates/substrate-daemon/src/app/images.rs`; bundle `0.31.0`). Nothing parses a manifest, a
  config or a whiteout.
- The SDK has no image call (`crates/b10x-substrate-sdk/src/lib.rs:1593` sets `image: None`).

## Outcome

A caller names an image by the digest of its OCI manifest and sends the manifest, its config and
its layers as blobs by digest through the chunked upload. The SDK takes an OCI image layout
directory and sends its blobs. Each blob is compared with its digest before it is parsed. The
layers are applied in order, whiteouts included, into one tree per manifest digest, under every
rule of ADR 0055 decision 4. A read of the manifest digest answers the record `available`, or
`image.not-found`. The fact `image.oci` is published only where a throwaway OCI image was unpacked
and a run read a file of it. An exec start naming the digest runs on the tree, as on a tar tree
today.

## Scope

- `crates/substrate-host/src/image/`: an `oci` module (manifest and config parse, layer order,
  whiteouts) beside `unpack.rs`; `store.rs` for blob staging and the tree per manifest digest.
- `crates/substrate-host/src/image_port.rs`, `crates/substrate-host/src/probe.rs`: the port and
  the fact.
- `crates/substrate-daemon/src/app/images.rs`: blob and manifest operations.
- `crates/substrate-wire/src/lib.rs`, `xtask/bundle-source/<next>/`,
  `contracts/substrate-wire/<next>/`: the successor bundle, its refusals
  (`image.index-unserved`, `image.layer-media-type-unserved`, `image.layers-exceeded`) and their
  vectors; `xtask/src/bundle/` for its check.
- `crates/b10x-substrate-sdk/src/`: an image client that uploads a layout.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: the images lane function; `AGENTS.md`
  invariant 6 and the lane counts.

## Domain relations

No ess/1 document of this repository declares an image, a layer or a blob.

- Image record -> subject, many-to-one, held per subject; the tree is shared per digest and goes
  when no available record names it and no run holds it. Inferable (inferred from
  `crates/substrate-host/src/image/store.rs:109-131`, `ImageHold`, and the amendment of ADR 0055
  of 2026-11-28; no ess/1 document declares it).
- OCI image -> layer, one-to-many, ordered by the manifest; one layer blob may serve many images.
  Inferable (the `layers` array of the OCI image manifest specification; no ess/1 document
  declares it).
- Unpacked tree -> manifest digest, one-to-one. Inferable (inferred from the tree per digest of
  `crates/substrate-host/src/image/store.rs`, carried over from the archive digest; no ess/1
  document declares it).

## Tests stay fast

The manifest, config and whiteout rules are unit cases on images built in memory by the tar writer
of `crates/substrate-host/src/image/test_archive.rs`, each well under 1 s, in the gate test step.
The real run is one case of the existing images function of
`crates/substrate-daemon/tests/runtime_vectors.rs` (`runtime_clean_room_runs_on_images`). It runs
on its delegated lane with the static program that function already builds, wrapped as a
one-layer and a two-layer OCI image in memory. No registry, no pull, no Docker. The function stays
under the 60 s bound with its daemon started once. The case is timed before it is added, and a
time over 5 s is named in the change.

## Acceptance

A caller that uploads the blobs of an OCI image by digest reads the image present, can run a file
of it, and gets a named refusal for every bad digest, kind or bound:

1. Delegated lane: a two-layer image whose upper layer whites out `/etc/removed` and makes `/opt`
   opaque is uploaded blob by blob. `GET /v1/images/<manifest digest>` answers `available`; an exec
   on it reads `/etc/os-release` from the upper layer, and finds neither `/etc/removed` nor any
   lower entry of `/opt`. The runner prints `runtime images oci-layers: executed`.
2. A layer blob sent under another digest is `image.digest-mismatch` with the observed digest, and
   no staging file or record of it remains (checked on the host). An index is
   `image.index-unserved`, a `tar+zstd` layer `image.layer-media-type-unserved`, and a layer that
   holds a `..` path `image.entry-refused`. Each is compared with its vector.
3. Portable lane: `image.oci` is absent, and an OCI manifest create is refused by name before any
   blob is read.
4. An SDK test uploads an OCI image layout directory made by the test, and reads the record
   `available` with the manifest digest of the layout `index.json`.
5. `bash scripts/gate.sh` exits 0, every released bundle byte for byte unchanged.

## Depends on

`story:root-filesystem-from-a-digest-named-archive` (the store, the upload and the view), and the
acceptance of the architecture decision record (invariant 8).
