---
format: aep.planning-md/3
id: story:oci-image-received-as-blobs-by-digest
kind: story
status: implemented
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
  path: crates/substrate-daemon/src/app/tests/images.rs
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
revision: 10
transitions:
- {from: "draft", to: "proposed", at: "2026-11-30T16:36:03Z", actor: "human:operator", revision: 7}
- {from: "proposed", to: "active", at: "2026-11-30T16:36:03Z", actor: "human:operator", revision: 8, decided_on: {"recorded":{"approval":1}}}
- {from: "active", to: "implemented", at: "2026-11-30T20:27:51Z", actor: "human:operator", revision: 10, decided_on: {"recorded":{"test_result":1,"approval":1}}}
---
# Story: an OCI image is received as blobs by digest and unpacked into one read-only tree

## Where the requirement comes from

Item 1 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
stories `container-runtime-adapter`, outcome "the `images` adapter of kind `Image`", and
`ports-node-images-local`): over the wire, a caller hands Substrate an OCI image by digest,
Substrate verifies the digests, unpacks the layers into a root filesystem it owns, and answers
present, absent or digest-mismatch. The stakeholder is the session that maintains `weft`.
Decided by ADR 0059 (`adr/0059-the-daemon-unpacks-an-oci-image-by-digest-and-runs-it-rootless-under-the-host-drivers-confinement.md`,
carrying `architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver`,
D7 = A), decisions 2 to 4, 9 and 10, and its Q4 A (blobs removed after unpack).

## Found

- An image is the sha256 of a gzip tar and nothing else
  (`crates/substrate-host/src/image.rs:3`; ADR 0055 decision 1). ADR 0055 decision 9 keeps OCI
  images unserved; ADR 0059 reverses it for OCI images.
- The chunked upload, the digest-first order and the unpack rules exist for one archive
  (`crates/substrate-host/src/image/store.rs`, `unpack.rs`, `tar.rs`; routes in
  `crates/substrate-daemon/src/app/images.rs`; bundle `0.31.0`). Nothing parses a manifest, a
  config or a whiteout.
- The create takes only `digest` and `size_bytes`
  (`contracts/substrate-wire/0.31.0/schemas/inputs/images-create.json`), the chunk only `offset`
  and `content` (`images-chunk.json`), the complete nothing (`images-complete.json`). No member
  names a kind of image or a blob.
- A refusal at the complete removes the record and its bytes (`images-complete.json`,
  description); the host checks of that are cases [3] and [6] of the delegated images function
  (`crates/substrate-daemon/tests/runtime_vectors.rs:10070`, `:10148`: `<store>/staging` empty).
- One subject holds at most `MAX_IMAGE_RECORDS_PER_SUBJECT` (16) image records and
  `MAX_RECEIVING_IMAGES_PER_SUBJECT` (4) receiving ones (`crates/substrate-wire/src/lib.rs:283-290`).
- On the portable lane every image create and every exec start naming an image is
  `image.archive-unserved` (501) (`crates/substrate-daemon/tests/runtime_vectors.rs:9922`, `:9944`).
- The SDK has no image call, and both of its starts set `image: None`
  (`crates/b10x-substrate-sdk/src/lib.rs:1593` for a session, `:2090` for an exec). `Machine`
  exposes the fact set as `facts` (`crates/b10x-substrate-sdk/src/model.rs:27`).
- The delegated images cases are the seven names of `IMAGE_DELEGATED_NAMES`
  (`crates/substrate-daemon/tests/runtime_vectors.rs:9622`), each required by its line in
  `scripts/delegated-lane.sh:869-875`. The program they run, `IMAGE_PROGRAM` (`:9633-9655`), knows
  `cat <path>` and `sleep <n>`.
- `scripts/gate.sh:132-134` runs `cargo xtask check-bundles` over `0.5.0` to `0.31.0`. No
  `0.32.0` exists under `xtask/bundle-source/` or `contracts/substrate-wire/`, and no story in the
  store names a successor number (each says `<next>`).

## Outcome

A caller names an OCI image by the digest of its manifest and sends the manifest, its config and
its layers as blobs by digest through the chunked upload of ADR 0055 decision 2. The wire shape,
in bundle `0.32.0`:

- **Create.** `POST /v1/images` takes an optional `kind`, `archive` (the default, as in `0.31.0`)
  or `oci`. With `kind: "oci"`, `digest` is the manifest digest and `size_bytes` is the bytes of
  the manifest, the config and the layers summed, so the existing bound on `size_bytes`
  (`MAX_IMAGE_ARCHIVE_BYTES`) and the store's charge at create are the image-wide compressed bound
  of ADR 0059 decision 4. One receiving record per image, however many blobs.
- **Blobs.** `POST /v1/images/<manifest digest>/chunks` takes an optional `blob`, an image digest;
  absent, it is the record's own digest (the archive, or the manifest). `offset` counts the bytes
  of that blob received. An `archive` record takes one blob, its own digest; an `oci` record takes
  at most `MAX_IMAGE_LAYERS` + 2 blobs (manifest, config, layers). A chunk that opens a blob past
  its record's count is `image.layers-exceeded`. No route is added.
- **Order.** The create comes first; then the chunks of every blob, in any order between blobs and
  in offset order within one; then `POST /v1/images/<manifest digest>/complete`, unchanged, which
  is the complete of the manifest of ADR 0059 decision 3 and the only step that compares or parses.
  The SDK sends the manifest, the config, then the layers in manifest order.

At the complete, in this order: the received bytes summed equal `size_bytes`, else
`image.size-mismatch`; the manifest blob's sha256 equals the record's digest, else
`image.digest-mismatch`; the manifest is parsed (an index or manifest list is
`image.index-unserved`, more than `MAX_IMAGE_LAYERS` (128) layers `image.layers-exceeded`, a layer
media type other than `tar` or `tar+gzip` `image.layer-media-type-unserved`); then the config and
each layer descriptor: its staged size equals the descriptor's size (a blob never sent has 0 bytes)
else `image.size-mismatch`, and its sha256 equals the descriptor's digest else
`image.digest-mismatch` stating the observed digest, each before the blob is parsed. The layers are
applied in order, whiteouts included, into one tree per manifest digest, under every rule of ADR
0055 decision 4. What each refusal of the complete leaves:

- **Total size-mismatch** (received bytes summed other than `size_bytes`): the record and every
  staged blob are kept and the upload may continue, as for a short archive on main, where the
  daemon refuses before it touches the upload (`crates/substrate-daemon/src/app/images.rs:716-735`;
  `crates/substrate-daemon/src/app/tests/images.rs:319`).
- **Per-blob size-mismatch** (the config or a layer staged at a size other than its descriptor's,
  0 bytes where never sent): the record and every staged blob are removed. The total already
  equals `size_bytes` at this point, so no further chunk could complete the image (a chunk past
  `size_bytes` is itself `image.size-mismatch`); the daemon takes the path it takes today for
  every refusal the driver returns at the complete (`finish_removing`, `images.rs:780-788`). The
  message names the blob's digest, its descriptor size and its staged size.
- **Every other refusal of the complete** (`image.digest-mismatch`, `image.index-unserved`,
  `image.layers-exceeded`, `image.layer-media-type-unserved`, `image.entry-refused`, and the
  unpack bounds): the record and every staged blob are removed, as a digest mismatch or a refused
  archive is on main (`images-complete.json`, description).

Once the tree is published every staged blob is removed (ADR 0059 decision 3, Q4 A). A read of the manifest digest answers the record `available`, or
`image.not-found`.

The fact `image.oci` is published only where a throwaway OCI image was unpacked and a run read a
file of it; a daemon with the image store but without that fact refuses a create with `kind:
"oci"` `image.oci-unserved` (501) before any byte is staged. A daemon without the store answers
`image.archive-unserved` first, as today. An exec or session start naming the manifest digest runs
on the tree, as on a tar tree today.

The SDK gains an image client: it uploads a tar archive by the routes of bundle `0.31.0`, uploads
the blobs of an OCI image layout directory (the one manifest descriptor of its `index.json`), reads
and deletes an image. Its exec and session starts take an `image` member, and `Machine` gains one
accessor, `image_oci()`, true where the snapshot states the `image.oci` fact.

Choices this story makes where ADR 0059 leaves them open: the member `kind` and its value `oci`; the
member `blob` on the existing chunk route rather than a blob route; `size_bytes` as the sum of all
blobs; the per-record blob count and its refusal by `image.layers-exceeded`; a blob never sent
refused `image.size-mismatch`; a total size-mismatch that keeps the record (main's behaviour) and a
per-blob size-mismatch that removes it (main's path for a driver refusal at the complete); and bundle number `0.32.0` (ADR 0059 "Not decided here"). Each is
the smallest that ADR 0059 decisions 2 to 4 allow: no route, no new record state, and no refusal
beyond `image.index-unserved` and `image.layer-media-type-unserved` (named by the ADR),
`image.layers-exceeded` (for its `MAX_IMAGE_LAYERS`) and `image.oci-unserved` (for the fact of its
decision 9).

## Scope

- `crates/substrate-host/src/image/`: an `oci` module (manifest and config parse, layer order,
  whiteouts) beside `unpack.rs`; `store.rs` for blobs staged under the one upload of a record, the
  blob count, and the tree per manifest digest; `tests.rs` for its unit cases.
- `crates/substrate-host/src/image_port.rs`, `crates/substrate-host/src/probe.rs`: the port (an
  append names its blob) and the fact.
- `crates/substrate-daemon/src/app/images.rs`: the `kind` and `blob` members, and the admission of
  `image.oci-unserved`; `crates/substrate-daemon/src/app/tests/images.rs` for its unit case.
- `crates/substrate-wire/src/lib.rs`, `xtask/bundle-source/0.32.0/`,
  `contracts/substrate-wire/0.32.0/`: bundle `0.32.0` (predecessor `0.31.0`), the `kind` and
  `blob` members, the `image.oci` fact, `MAX_IMAGE_LAYERS`, the refusals `image.oci-unserved`,
  `image.index-unserved`, `image.layer-media-type-unserved`, `image.layers-exceeded`, and a vector
  for each; `xtask/src/bundle/` for a module that holds each to its `substrate_wire` row.
- `crates/b10x-substrate-sdk/src/lib.rs`, `model.rs`: the image client (tar archive and OCI
  layout), the `image` member of `CommandBuilder` and `PipeSessionBuilder` (`lib.rs:1593`,
  `:2090`), and `Machine::image_oci()`.
- `crates/b10x-substrate-sdk/tests/managed.rs`: one portable and one delegated SDK case.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: a portable case in `check_images_unserved`,
  eight new names in `IMAGE_DELEGATED_NAMES` (its length goes from 7 to 15) with their cases in
  `check_confined_images`, and an OCI blob writer beside `ImageTar`.
- `scripts/delegated-lane.sh`: eight new images lines after `:875`, and the SDK line beside
  `:776-778`. `scripts/gate.sh`: `0.32.0` after `0.31.0` in the `check-bundles` list (`:134`).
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
  record of its manifest and is gone once the tree is published or the complete is refused.
  Decided in ADR 0059 decision 3 and Q4 A; the record bound is read from
  `crates/substrate-wire/src/lib.rs:283-290`.
- Unpacked tree -> manifest digest, one-to-one. Inferable (inferred from the tree per digest of
  `crates/substrate-host/src/image/store.rs`, carried over from the archive digest; no ess/1
  document declares it).

## Tests stay fast

The manifest, config, whiteout, blob-count and admission rules are unit cases on images built in
memory by the tar writer of `crates/substrate-host/src/image/test_archive.rs`, each well under 1 s,
in the gate test step. The portable wire and SDK cases each start one daemon without a store and
make a few calls. The real runs are cases of the existing images function of
`crates/substrate-daemon/tests/runtime_vectors.rs` (`runtime_clean_room_runs_on_images`), on its
delegated lane, against the daemon it already starts once, with the static program that function
already builds wrapped as a one-layer, a two-layer and a twenty-layer OCI image in memory. No
registry, no pull, no Docker, no network. Every test, the images function included, stays under
the 60 s per-test bound that cargo-nextest enforces; the delegated SDK case is one function of
`tests/managed.rs` under the same bound. The images function and each new test are timed before
and after, and a time over 5 s is named in the change. The test step stays within its 120 s
budget.

## Acceptance

A caller that uploads the blobs of an OCI image by digest reads the image present, can run a file
of it through the wire and the SDK, and gets a named refusal for every bad digest, kind or bound.
Each item is red on main today: no create takes `kind`, no chunk takes `blob`, none of the names,
lines, tests or refusals below exists, `IMAGE_DELEGATED_NAMES` has seven entries, and the SDK has
no image call. "Compared with its row" means the answer's status and code equal the
`substrate_wire` refusal row, and `cargo xtask check-bundles 0.32.0` holds the bundle's vector of
that refusal to the same row. "Nothing left" means, read on the host by the images function:
`<store>/staging` has no entry, `<store>/trees` has no entry of that digest, and `GET
/v1/images/<manifest digest>` answers `image.not-found`.

1. Delegated lane: a two-layer image whose upper layer whites out `/etc/removed` and makes `/opt`
   opaque is uploaded blob by blob. `GET /v1/images/<manifest digest>` answers `available`; an exec
   on it reads `/etc/os-release` from the upper layer, and finds neither `/etc/removed` nor any
   lower entry of `/opt`. The runner prints `runtime images oci-layers: executed`.
2. Delegated lane, after item 1's complete answered `available`: `<store>/staging` has no entry and
   `<store>/trees` holds the tree of the manifest digest, read on the host. The runner prints
   `runtime images oci blobs gone after publish: executed`.
3. Delegated lane, each against the daemon of item 1, each compared with its row, and nothing left
   after each:
   - a layer blob whose bytes are not those of its descriptor digest: the complete is
     `image.digest-mismatch` and its message states the observed digest; the runner prints
     `runtime images oci digest mismatch leaves nothing: executed`;
   - a manifest that is an OCI image index: `image.index-unserved`; `runtime images oci index:
     executed`;
   - a layer of media type `tar+zstd`: `image.layer-media-type-unserved`; `runtime images oci zstd
     layer: executed`;
   - a layer that holds `../escape`: `image.entry-refused` naming the entry, and no `escape` beside
     or above the store; `runtime images oci parent component: executed`.
4. Bounds, delegated lane: a manifest naming 129 layers, sent with one layer blob whose bytes do not
   match its descriptor, is `image.layers-exceeded` (not `image.digest-mismatch`, so no layer blob
   was compared), compared with its row, nothing left; the runner prints `runtime images oci layers
   exceeded: executed`. An image of 20 one-file layers uploads and reads `available` while the
   subject holds one receiving record, so 22 blobs pass where `MAX_IMAGE_RECORDS_PER_SUBJECT` is 16;
   the runner prints `runtime images oci-many-layers: executed`. Unit case in the gate test step,
   `crates/substrate-host/src/image/tests.rs`
   `an_oci_upload_takes_at_most_130_blobs_and_an_archive_upload_one`: the 131st blob of an `oci`
   upload and a second blob of an `archive` upload are `image.layers-exceeded`, and the refused
   chunk stages no file.
5. Items 1 to 4 are required by the lane: the eight names are entries 7 to 14 of
   `IMAGE_DELEGATED_NAMES`, and `scripts/delegated-lane.sh` lists each `runtime images oci …:
   executed` line above in its images loop (after `:875`), so the lane exits 1 when one is not
   printed.
6. Admission, gate test step. Unit case `crates/substrate-daemon/src/app/tests/images.rs`
   `without_the_oci_fact_an_oci_create_is_unserved_and_recorded_as_refused`: a snapshot with
   `image.archive` and without `image.oci` refuses `{kind: "oci"}` `image.oci-unserved` (501) at
   `kind`, compared with its row, the operation recorded refused, no upload begun. Portable lane:
   `runtime_clean_room_runs_on_images` (`check_images_unserved`) sends a create with `kind: "oci"`
   and reads `image.archive-unserved` (501), as for an archive.
7. Size-mismatch, gate test step, each compared with the `image.size-mismatch` row (422):
   - per blob, store: `crates/substrate-host/src/image/tests.rs`
     `a_blob_whose_size_is_not_its_descriptors_is_a_size_mismatch_and_leaves_nothing`, on the real
     store: an OCI upload whose total equals `size_bytes` but whose layer is staged one byte short
     and whose config one byte long, and a second one whose layer was never sent (its bytes under an
     unnamed blob), each completes to `ImageError::SizeMismatch` naming that blob's digest, its
     descriptor size and its staged size (0 for the unsent one), with staging and trash empty and
     no tree published;
   - per blob, daemon: `crates/substrate-daemon/src/app/tests/images.rs`
     `an_oci_blob_off_its_descriptor_size_is_a_size_mismatch_and_removes_the_record`: the complete
     answers 422 `image.size-mismatch`, the operation is recorded terminal (`finish_removing`, as for every driver refusal at the complete), a `GET` of the manifest
     digest answers `image.not-found`, and the driver holds no upload or tree;
   - total, daemon, same file: `an_oci_upload_short_of_its_size_is_a_size_mismatch_and_continues`:
     an `oci` record with one byte of `size_bytes` missing answers `image.size-mismatch` at
     `size_bytes`, the record stays `receiving` with its `received_bytes`, and after the missing
     chunk the complete answers `available`.

   Red on main: none of the three tests exists, and a create with `kind` is refused by the schema
   of `images-create.json` (`additionalProperties: false`).
8. SDK. Delegated lane, `crates/b10x-substrate-sdk/tests/managed.rs`: a test writes an OCI image
   layout directory, uploads it with the SDK image client, and reads the record `available` under
   the digest of the manifest descriptor in its `index.json`; an exec built with
   `CommandBuilder::image` on that digest reads `/etc/os-release` of the image; a tar archive
   uploaded with the same client reads `available` under its sha256; `Machine::image_oci()` is
   true. It prints `sdk oci image delegated: executed`, and `scripts/delegated-lane.sh` requires
   that line beside `:776-778`. Portable, gate test step, same file:
   `an_oci_image_is_unserved_by_name_without_the_fact` asserts `Machine::image_oci()` is false on a
   managed daemon without a store, and that the client's upload of an OCI layout is refused
   `image.archive-unserved` at `digest`.
9. Bundle `0.32.0`: `scripts/gate.sh` ends its `check-bundles` list (`:132-134`) with `0.31.0
   0.32.0`, `contracts/substrate-wire/0.32.0/bundle.json` names `0.31.0` as its predecessor, and
   `cargo xtask check-bundles 0.32.0` exits 0 (on main it fails: no `0.32.0` source or bundle).
   `bash scripts/gate.sh` exits 0 with every released bundle byte for byte unchanged. This story
   claims `0.32.0`; the other drafts that cut a successor
   (`story:host-driver-supervised-workload`, `story:inbound-endpoint-for-a-confined-exec`,
   `story:a-start-delivers-a-per-run-secret-value` and the later stories of this epic) name no
   number and take the next free one after it.

## Depends on

`story:root-filesystem-from-a-digest-named-archive` (the store, the upload and the view; shipped
in bundle `0.31.0`) and ADR 0059 (accepted; `adr/` before code, invariant 8).
