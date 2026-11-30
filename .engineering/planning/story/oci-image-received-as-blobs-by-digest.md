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
scope:
- confidence: cited
  path: AGENTS.md
- confidence: cited
  path: crates/b10x-substrate-sdk/src/lib.rs
- confidence: cited
  path: crates/b10x-substrate-sdk/src/model.rs
- confidence: cited
  path: crates/b10x-substrate-sdk/tests/managed.rs
- confidence: cited
  path: crates/substrate-daemon/src/app/images.rs
- confidence: cited
  path: crates/substrate-daemon/tests/runtime_vectors.rs
- confidence: cited
  path: crates/substrate-host/src/image
- confidence: cited
  path: crates/substrate-host/src/image_port.rs
- confidence: cited
  path: crates/substrate-host/src/probe.rs
- confidence: cited
  path: crates/substrate-wire/src/lib.rs
- confidence: cited
  path: scripts/delegated-lane.sh
- confidence: cited
  path: scripts/gate.sh
- confidence: cited
  path: xtask/src/bundle
revision: 3
---
# Story: an OCI image is received as blobs by digest and unpacked into one read-only tree

## Where the requirement comes from

Item 1 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
stories `container-runtime-adapter`, outcome "the `images` adapter of kind `Image`", and
`ports-node-images-local`): over the wire, a caller hands Substrate an OCI image by digest,
Substrate verifies the digests, unpacks the layers into a root filesystem it owns, and answers
present, absent or digest-mismatch. The stakeholder is the session that maintains `weft`.
Decided by `architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver`
(accepted, D7 = A), decisions 2 to 4 and 9, and its Q4 (blobs removed after unpack).

## Found

- An image is the sha256 of a gzip tar and nothing else
  (`crates/substrate-host/src/image.rs:3`;
  `adr/0055-the-daemon-unpacks-a-root-filesystem-from-a-sha256-named-archive.md:47`). ADR 0055
  decision 9 keeps OCI images unserved (`:184`).
- The chunked upload, the digest-first order and the unpack rules exist for one archive
  (`crates/substrate-host/src/image/store.rs`, `unpack.rs`, `tar.rs`; routes in
  `crates/substrate-daemon/src/app/images.rs`; bundle `0.31.0`). Nothing parses a manifest, a
  config or a whiteout.
- One subject holds at most `MAX_IMAGE_RECORDS_PER_SUBJECT` (16) image records and
  `MAX_RECEIVING_IMAGES_PER_SUBJECT` (4) receiving ones (`crates/substrate-wire/src/lib.rs:285-290`).
- On the portable lane every image create and every exec start naming an image is
  `image.archive-unserved` (501) (`crates/substrate-daemon/tests/runtime_vectors.rs:9922`, `:9944`).
- The SDK has no image call, and both of its starts set `image: None`
  (`crates/b10x-substrate-sdk/src/lib.rs:1593` for a session, `:2090` for an exec).
- The delegated images cases are the seven names of `IMAGE_DELEGATED_NAMES`
  (`crates/substrate-daemon/tests/runtime_vectors.rs:9622`), each required by its line in
  `scripts/delegated-lane.sh:869-875`. The program they run, `IMAGE_PROGRAM` (`:9633-9655`), knows
  `cat <path>` and `sleep <n>`.

## Outcome

A caller names an image by the digest of its OCI manifest. It opens one receiving image record for
that digest and sends the manifest, its config and its layers as blobs by digest through the
chunked upload. A blob is not an image record: the blobs of one image are staged under its one
receiving record and count only against the bounds of that image (the compressed bytes summed, the
unpacked bytes, the entries, and `MAX_IMAGE_LAYERS`, 128). Each blob is compared with its digest
before it is parsed. The layers are applied in order, whiteouts included, into one tree per
manifest digest, under every rule of ADR 0055 decision 4, and the blobs are removed once the tree
is published. A read of the manifest digest answers the record `available`, or `image.not-found`.
The fact `image.oci` is published only where a throwaway OCI image was unpacked and a run read a
file of it; a daemon with the image store but without that fact refuses a manifest create
`image.oci-unserved` (501). An exec or session start naming the digest runs on the tree, as on a
tar tree today.

The SDK gains an image client: it uploads a tar archive by the routes of bundle `0.31.0`, uploads
the blobs of an OCI image layout directory, reads and deletes an image. Its exec and session starts
take an `image` member, and `Machine` gains one accessor, `image_oci()`, for the fact this story
publishes.

## Scope

- `crates/substrate-host/src/image/`: an `oci` module (manifest and config parse, layer order,
  whiteouts) beside `unpack.rs`; `store.rs` for blob staging under the receiving record and the
  tree per manifest digest.
- `crates/substrate-host/src/image_port.rs`, `crates/substrate-host/src/probe.rs`: the port and
  the fact.
- `crates/substrate-daemon/src/app/images.rs`: blob and manifest operations, and the admission of
  `image.oci-unserved`.
- `crates/substrate-wire/src/lib.rs`, `xtask/bundle-source/<next>/`,
  `contracts/substrate-wire/<next>/`: the successor bundle, `MAX_IMAGE_LAYERS`, its refusals
  (`image.oci-unserved`, `image.index-unserved`, `image.layer-media-type-unserved`,
  `image.layers-exceeded`) and their vectors; `xtask/src/bundle/` for its check.
- `crates/b10x-substrate-sdk/src/lib.rs`, `model.rs`: the image client (tar archive and OCI
  layout), the `image` member of `CommandBuilder` and `PipeSessionBuilder` (`lib.rs:1593`,
  `:2090`), and `Machine::image_oci()`.
- `crates/b10x-substrate-sdk/tests/managed.rs`: the SDK cases.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: the images lane function; new names in
  `IMAGE_DELEGATED_NAMES`; an OCI layout writer beside `ImageTar`.
- `scripts/delegated-lane.sh`: the new images lines (`:869-875`) and the SDK lines
  (`:776-778`). `scripts/gate.sh`: the successor bundle in the `check-bundles` list (`:134`).
- `AGENTS.md` invariant 6 and the lane counts.

## Domain relations

No ess/1 document of this repository declares an image, a layer or a blob.

- Image record -> subject, many-to-one, held per subject; the tree is shared per digest and goes
  when no available record names it and no run holds it. Inferable (inferred from
  `crates/substrate-host/src/image/store.rs:109-131`, `ImageHold`, and the amendment of ADR 0055
  of 2026-11-28; no ess/1 document declares it).
- OCI image -> layer, one-to-many, ordered by the manifest; one layer blob may serve many images.
  Inferable (the `layers` array of the OCI image manifest specification; no ess/1 document
  declares it).
- Blob -> image record, many-to-one while receiving; a blob is staged under the one receiving
  record of its manifest and is gone once the tree is published. Decided in the accepted ADR,
  decision 3 and Q4 A; the record bound is read from `crates/substrate-wire/src/lib.rs:285-290`.
- Unpacked tree -> manifest digest, one-to-one. Inferable (inferred from the tree per digest of
  `crates/substrate-host/src/image/store.rs`, carried over from the archive digest; no ess/1
  document declares it).

## Tests stay fast

The manifest, config, whiteout and admission rules are unit cases on images built in memory by the
tar writer of `crates/substrate-host/src/image/test_archive.rs`, each well under 1 s, in the gate
test step. The real runs are cases of the existing images function of
`crates/substrate-daemon/tests/runtime_vectors.rs` (`runtime_clean_room_runs_on_images`), on its
delegated lane, with the static program that function already builds wrapped as a one-layer, a
two-layer and a twenty-layer OCI image in memory. No registry, no pull, no Docker. The function
starts its daemon once and stays under the 60 s per-test bound; the SDK case is one function of
`tests/managed.rs` under the same bound. Each case is timed before it is added, and a time over
5 s is named in the change. The test step stays within its 120 s budget.

## Acceptance

A caller that uploads the blobs of an OCI image by digest reads the image present, can run a file
of it through the wire and the SDK, and gets a named refusal for every bad digest, kind or bound.
Each item is red today: no route takes a blob, no code below exists, and the SDK has no image call.

1. Delegated lane: a two-layer image whose upper layer whites out `/etc/removed` and makes `/opt`
   opaque is uploaded blob by blob. `GET /v1/images/<manifest digest>` answers `available`; an exec
   on it reads `/etc/os-release` from the upper layer, and finds neither `/etc/removed` nor any
   lower entry of `/opt`. The runner prints `runtime images oci-layers: executed`, and
   `scripts/delegated-lane.sh` requires that line.
2. A layer blob sent under another digest is `image.digest-mismatch` with the observed digest, and
   no staging file or record of it remains (checked on the host). An index is
   `image.index-unserved`, a `tar+zstd` layer `image.layer-media-type-unserved`, and a layer that
   holds a `..` path `image.entry-refused`. Each is compared with its vector.
3. Bounds: a manifest naming 129 layers is `image.layers-exceeded`, compared with its vector,
   before any layer blob is read. Delegated lane: an image of 20 one-file layers uploads and reads
   `available` while the subject holds one receiving record, so 22 blobs pass where
   `MAX_IMAGE_RECORDS_PER_SUBJECT` is 16; the runner prints `runtime images oci-many-layers:
   executed`.
4. A unit case of the create admission: a snapshot with `image.archive` and without `image.oci`
   refuses a manifest create `image.oci-unserved` (501) before any blob is read, compared with its
   vector. The portable lane still answers `image.archive-unserved` first, as today.
5. SDK, delegated lane: a test writes an OCI image layout directory, uploads it with the SDK image
   client, and reads the record `available` under the digest of the manifest descriptor in its
   `index.json`. An exec built with `CommandBuilder::image` on that digest reads `/etc/os-release`
   of the image. A tar archive uploaded with the same client reads `available` under its sha256.
   `Machine::image_oci()` is true there and false on the portable lane. The test prints `sdk oci
   image delegated: executed`, and `scripts/delegated-lane.sh` requires that line.
6. `bash scripts/gate.sh` exits 0 with the successor bundle in its `check-bundles` list, every
   released bundle byte for byte unchanged.

## Depends on

`story:root-filesystem-from-a-digest-named-archive` (the store, the upload and the view; shipped
in bundle `0.31.0`) and the accepted architecture decision record, carried by a numbered ADR under
`adr/` before code (invariant 8).
