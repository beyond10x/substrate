---
format: aep.planning-md/3
id: story:oci-run-writes-to-a-private-top-removed-at-its-end
kind: story
status: active
title: A run on an OCI image writes to a private top over its read-only layers, removed when the run ends
summary: Every run on an OCI image (exec, session, workload) roots on an overlay of the tree with a tmpfs top charged to memory.max, gone at stop, exit, policy restart and daemon restart; image kind recorded at publish; fact image.writable-top; bundle 0.36.0.
owner: substrate
relations:
- decomposes: epic:oci-image-runs-rootless-on-the-host-driver
- depends_on: story:oci-image-received-as-blobs-by-digest
- depends_on: story:host-driver-supervised-workload
- depends_on: story:a-workload-restarts-by-policy-and-ends-with-its-lease
- depends_on: story:workload-spec-names-its-user-and-stop
scope:
- confidence: cited
  path: .github/workflows/release-lanes.yml
- confidence: cited
  path: crates/b10x-substrate-sdk/src/model.rs
- confidence: cited
  path: crates/substrate-daemon/src/app/images.rs
- confidence: inferred
  path: crates/substrate-daemon/src/app/tests
- confidence: inferred
  path: crates/substrate-daemon/src/app/tests.rs
- confidence: cited
  path: crates/substrate-daemon/src/app/workloads.rs
- confidence: cited
  path: crates/substrate-daemon/tests/runtime_vectors.rs
- confidence: inferred
  path: crates/substrate-host/src/image.rs
- confidence: cited
  path: crates/substrate-host/src/image/store.rs
- confidence: cited
  path: crates/substrate-host/src/image/view.rs
- confidence: cited
  path: crates/substrate-host/src/probe.rs
- confidence: cited
  path: crates/substrate-host/src/process.rs
- confidence: cited
  path: crates/substrate-store/src/images.rs
- confidence: cited
  path: crates/substrate-wire/src/lib.rs
- confidence: cited
  path: scripts/delegated-lane.sh
- confidence: cited
  path: scripts/gate.sh
- confidence: cited
  path: test-support/image_archive.rs
- confidence: inferred
  path: xtask/src/bundle.rs
- confidence: inferred
  path: xtask/src/bundle/writable_top.rs
revision: 10
transitions:
- {from: "draft", to: "proposed", at: "2026-12-01T06:19:17Z", actor: "human:operator", revision: 9}
- {from: "proposed", to: "active", at: "2026-12-01T06:19:18Z", actor: "human:operator", revision: 10, decided_on: {"recorded":{"approval":1}}}
---
# Story: a run on an OCI image writes to a private top over its read-only layers, removed when the run ends

## Where the requirement comes from

Item 2 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
story `container-runtime-adapter`, outcome items 1 and 2): a workload runs "in its own writable
root filesystem", and a stop "removes its writable root". The stakeholder is the session that
maintains `weft`.

## Decided by

[ADR 0059](../../../adr/0059-the-daemon-unpacks-an-oci-image-by-digest-and-runs-it-rootless-under-the-host-drivers-confinement.md)
(accepted, D7 = A): decision 7 (`:94-101`, the root of an OCI run is an overlay with a tmpfs top
charged to `memory.max`, gone at a stop, an exit, a restart by policy and a daemon restart),
decision 9 (`:107-113`, the fact `image.writable-top`) and decision 10 (`:114-115`, a successor
bundle with a vector for each refusal). It amends ADR 0055 decision 7 for an OCI run (`:119-121`).
Three decisions of this story, taken 2026-12-01:

- **D-a, the kind of an image is recorded.** The store records an image's kind when it is
  published, `archive` or `oci`; rows written before this change read `archive`. The tree the
  driver holds for a run carries the same kind, and the driver builds the overlay by it.
- **D-b, every run on an OCI image gets the overlay.** As decision 7 is written: the root of
  every run on an OCI image, an exec, a session or a workload, is the overlay with a private top.
  The earlier draft's "an exec on an OCI image keeps the read-only view" is dropped. A run on an
  archive image keeps the read-only view of ADR 0055 decision 7 (§ 3 item 3, a regression guard).
- **Bundle `0.36.0`**, predecessor `0.35.0` (`story:workload-spec-names-its-user-and-stop`),
  `adds_routes: 0`.

## Found

- **Nothing records an image's kind once it is published.** The `images` table has no kind
  column (`crates/substrate-store/src/images.rs:57-71`), and the wire `Image` record has no kind
  member (`crates/substrate-wire/src/image_types.rs:71-87`). The kind lives only in the upload's
  key while the record is `receiving` (`crates/substrate-daemon/src/app/images.rs:169-189`). The
  driver's `ImageHold` holds a digest and a root descriptor, no kind
  (`crates/substrate-host/src/image/store.rs:132-150`).
- The view binds each top-level entry of the tree read-only by descriptor onto bubblewrap's tmpfs
  root (`crates/substrate-host/src/image/view.rs:3-8`, argv `:201-218`). Exec, session and
  workload runs use this same view: `prepare_image` (`crates/substrate-host/src/process.rs:1503`)
  is called by an exec start (`:1725`) and by a workload spawn
  (`crates/substrate-host/src/workload/run.rs:172`), and `command_with` puts `image.args()` in
  place of the system binds (`process.rs:3723`), then `--proc`, `--dev` (`:3727`) and
  `--tmpfs /tmp` (`:3733`).
- A mount target beneath a tree entry must be in the tree, reached with no symbolic link, of
  the kind its mount binds, else `image.mount-target-absent`
  (`crates/substrate-host/src/image/view.rs:15-19`, `:240-305`; ADR 0055 decision 7,
  `adr/0055-the-daemon-unpacks-a-root-filesystem-from-a-sha256-named-archive.md:151-154`). The
  reason given is that the tree is read-only.
- The `image.oci` proof runs the probe program on the read-only view and requires that it
  cannot create a file (`crates/substrate-host/src/image/oci.rs:268-341`; the probe program,
  `crates/substrate-host/src/image/view.rs:341-367`).
- Without a fact, a deploy is refused before any image check: decision 10 of ADR 0056 answers
  `workload.unserved` second and `image.not-found` or `image.archive-unserved` sixth, and puts
  members of later slices seventh
  (`adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md:195-204`).
  So the portable lane never reaches an image refusal of a workload. Every start on an image,
  exec, session and workload deploy, passes `admit_start_image`
  (`crates/substrate-daemon/src/app/images.rs:1120-1141`; callers `execs.rs:110`,
  `sessions.rs:380`, `workloads.rs:442`). A relaunch re-checks the predicates of the spec in
  `relaunch_refusal` (`crates/substrate-daemon/src/app/workloads.rs:452-472`), called at `:1736`.
  The start route (`workloads.rs:1145`) and the restart route check no fact before they dispatch.
- ADR 0056: a restart by policy waits `min(1,000 ms x 2^k, 60,000 ms)` (decision 5, `:127`), so
  the first restart comes 1,000 ms after an end and the second 2,000 ms after the next. A run has
  `memory.max` and `memory.swap.max` 0 in its own cgroup (decision 6, `:142-145`). A run ends with
  `cause: limit` when its cgroup counted an OOM kill (`crates/substrate-host/src/workload/run.rs:459-460`).
- The log ring of a workload is in the daemon's memory and survives the runs of its workload,
  not the daemon (`crates/substrate-host/src/workload/log.rs:1-7`).
- `IMAGE_PROGRAM` is in `test-support/image_archive.rs:24`, shared by the runtime vectors and the
  SDK's managed tests. It has `say`, `connect`, `userns`, `env`, `cat`, `sleep`, `ids`, `trap` and
  `ignore`; any other verb exits 2 (`:155`). `mkdir` alone cannot make `/var/new/file`, so one run
  needs several steps.
- Probed for this revision on a workstation, bubblewrap 0.13.0, kernel 6.18, with
  `--unshare-user --disable-userns --overlay-src <tree> --tmp-overlay /` and the host's `/usr`
  bound over it:
  - A run created `/etc/written`, removed the lower `/etc/os-release` and made `/var/new/file`,
    and read all three back. A second run on the same tree found none of the three changes. The
    tree on disk was unchanged (a digest of every path, size and mode).
  - `--ro-bind` onto `/etc/hosts`, absent from the tree, and onto `/opt/x/hosts`, whose parents
    the tree lacks, both worked over the overlay.
  - **The top is charged to the run's memory cgroup.** In a delegated cgroup with `memory.max`
    33,554,432 and `memory.swap.max` 0, a run that wrote 1 MiB at a time into its top stopped
    after 27 MiB, and the cgroup's `memory.events` read `oom_kill 2`. The writer was `sh` and
    `dd` in a hand-made cgroup, not the daemon. § 7 checks it through the daemon.
  - `--size` cannot bound the top: bubblewrap answers "--size must be followed by --tmpfs" when it
    comes before `--overlay-src`. `memory.max` is the top's only bound.
- **The hosted confinement lane has bubblewrap 0.9.0.** It installs it from apt
  (`.github/workflows/release-lanes.yml:92`), and the lane log of 2026-12-01 for commit
  `106f92d7a` reads `bwrap bubblewrap 0.9.0; restrict_unprivileged_userns=1` (from the version
  line at `:113`). `--overlay-src` and `--tmp-overlay` need 0.11.0. So `image.writable-top` would be
  absent there, and with D-b every run on an OCI image would be refused there too. That includes
  the existing case `runtime images oci-layers` (`scripts/delegated-lane.sh:897`) and
  `sdk oci image delegated` (`:783`, `crates/b10x-substrate-sdk/tests/managed.rs:1321`). The
  daemon image already builds a pinned bubblewrap 0.11.2 from source (`Dockerfile:50-51`).
- `scripts/delegated-lane.sh` fails its runtime-vectors block on any `: ABSENT (` line
  (`:872-875`) and requires the whole delegated inventory to execute (`:997-1015`). Only
  `require_staged` has the `?name|reason` form that accepts a named absence (`:495-532`).

## Outcome

The root of every run on an OCI image is an overlay: an exec, a session, a workload run, a
restart by policy and a relaunch after a daemon restart. The published tree is its read-only
lower layer, passed by path. Its top is a tmpfs in the run's mount namespace, charged to the run's
memory cgroup. The fixed mounts come over it. The run can create, change and remove any path of
its root. The tree is never changed, and the top is gone when the run ends: a second run of the
same image starts from the tree as published.

A run on an archive image keeps the read-only view by descriptor, unchanged.

The kind decides the view (D-a). The store's `images` row gains `kind` (`archive` | `oci`),
written at complete; earlier rows read `archive`. The driver's store records the kind of each
tree it publishes, and the record survives a daemon restart. A complete of kind `oci` on a tree
that already exists records `oci` for that tree. A tree with no record is `archive`. `ImageHold`
answers the kind and the tree's path.

**Limit: the overlay applies to an OCI image published on `0.36.0` or later, or uploaded again.**
An OCI image published before `0.36.0` reads `archive`. It keeps the read-only view it has today,
and it is not refused without the fact (§ 2 items 7 and 8). It gets the top only when it is
received again after every record of it was deleted. The store cannot tell such an image from an
archive with the data it holds, so the migration cannot mark it `oci`. Checked for this revision:

- the row's `upload` key, which names the kind, is set to NULL at `available`
  (`crates/substrate-store/src/images.rs:391`);
- the ledger keeps a request hash and an outcome, not the create's `kind`
  (`crates/substrate-store/src/schema.rs:57-77`), and the outcome is an `Image` record without
  kind;
- the blobs, the manifest among them, are removed once the tree is published (ADR 0059
  decision 3);
- a published tree holds only the unpacked files, whatever the kind.

`image.writable-top` (`const true`) is published only beside `image.oci`, and only where a
throwaway run on a probe tree read a tree file and wrote a file through its top, the tree was
unchanged after it, and a second throwaway run did not find that file. The `image.oci` proof stays
as it is, on the read-only descriptor view (`crates/substrate-host/src/image/oci.rs:268-341`).
The `image.writable-top` proof is the one that runs, and reads a tree file, through the overlay.
The read-only view stays in use for OCI images published before `0.36.0`.

Without the fact, a run on an OCI image is refused `image.writable-top-unserved` (501, address
`image`) and is never started on a read-only root. The refusal applies at:

- the admission of an exec, a session or a workload deploy, in `admit_start_image`, after
  `image.not-found` (step 7 of ADR 0056 decision 10);
- the start route and the restart route, before any driver call;
- the relaunch re-check, which ends the workload `failed`, `cause: start-failed`, with the code
  in its `workload.failed` event;
- the driver's `prepare_image`, for every spawn: this covers a restart by policy.

Over the overlay, a mount target that the tree lacks, or whose parents it lacks, is made on the
top; it is no longer `image.mount-target-absent`. A target reached through a symbolic link of
the tree, or present as the other kind, stays refused. `Machine` gains `writable_top()`.

## Scope

- `crates/substrate-host/src/image/view.rs`: the overlay arguments for an OCI hold
  (`--overlay-src <tree path> --tmp-overlay /`), the mount-target rule by kind, and the throwaway
  proof of `image.writable-top` with a probe program able to show the write and the absence.
- `crates/substrate-host/src/image/store.rs`, `crates/substrate-host/src/image.rs`: the kind of
  each published tree, `ImageHold::kind()` and its tree path.
- `crates/substrate-host/src/process.rs`: `prepare_image` refuses an OCI hold without the fact;
  `command_with` builds the overlay for an OCI hold.
- `crates/substrate-host/src/probe.rs`: the fact.
- `crates/substrate-store/src/images.rs`: the `kind` column and its migration.
- `crates/substrate-daemon/src/app/images.rs`: the kind written at complete; the refusal in
  `admit_start_image`. `crates/substrate-daemon/src/app/workloads.rs`: the refusal at the start
  and restart routes and in `relaunch_refusal`. Units in `src/app/tests/images.rs`,
  `src/app/tests/workloads.rs` and `src/app/tests.rs`.
- `crates/substrate-wire/src/lib.rs`: `IMAGE_WRITABLE_TOP_FACT`, `IMAGE_WRITABLE_TOP_UNSERVED`
  and `image_writable_top` on the facts.
- `crates/b10x-substrate-sdk/src/model.rs`: `Machine::writable_top()`.
- Bundle `0.36.0`: `xtask/bundle-source/0.36.0/`, `contracts/substrate-wire/0.36.0/`,
  `xtask/src/bundle.rs`, and a checker module `xtask/src/bundle/writable_top.rs`. Every read of
  `contracts/substrate-wire/0.35.0/` and every `substrate-wire/0.35.0` literal that stands for the
  current bundle moves to `0.36.0`, as the `0.35.0` change moved them. Examples:
  `ADVERTISED_CONTRACT_BUNDLE` (`crates/substrate-wire/src/lib.rs:18`), `:7445`,
  `crates/substrate-wire/src/workload_tests.rs:253`,
  `crates/b10x-substrate-conformance/src/registry.rs:17`,
  `crates/substrate-daemon/tests/runtime_vectors.rs:59` and `:3132`, and the SDK's
  `include_str!` reads in `crates/b10x-substrate-sdk/src/lib.rs`.
- `test-support/image_archive.rs`: `IMAGE_PROGRAM` gains these verbs:
  - `write <path> <text>` writes `<text>` and a newline, creating or truncating, and exits 3 on
    failure;
  - `rm <path>` and `mkdir <path>` each exit 3 on failure;
  - `absent <path>` prints `absent <path>` when the path does not exist, else prints
    `present <path>` and exits 5;
  - `fill <path> <mebibytes>` writes 1 MiB at a time and prints `filled <k>` after the k-th; on a
    failed write it prints `fill failed` and exits 4;
  - `seq <step>...` runs each argument, a verb and its operands split at spaces, in order, ends
    with the exit code of the first step that fails, and exits 0 after the last.

  The SDK's managed tests include the same file and use none of the new verbs.
- `crates/substrate-daemon/tests/runtime_vectors.rs`:
  - new cases in `runtime_clean_room_runs_on_images` (`check_confined_oci_images`, `:10353`,
    `IMAGE_DELEGATED_NAMES`) and in `runtime_clean_room_supervises_workloads` (an OCI image
    uploaded with `upload_oci`, `:9833`);
  - one case in `check_workload_relaunch` (`:11768`);
  - a `tree_digest` helper over every path, kind, mode and byte of a tree;
  - `DELEGATED_CASES` and `PORTABLE_CASES` move by the counts added.
- `scripts/delegated-lane.sh`: the new required lines and `runtime images elapsed`.
  `scripts/gate.sh`: `0.36.0` in the `check-bundles` list (`:132-135`).
  `.github/workflows/release-lanes.yml`: the confinement job builds the pinned bubblewrap 0.11.2.
  `AGENTS.md`, `STATUS.md`, `CHANGELOG.md`, `docs/design/01-contract.md`, and the website pages
  the `0.35.0` change touched.
- Not here: a secret file's path on the top (ADR 0059 decision 8,
  `story:per-run-secret-value-at-a-file-path`); the image config
  (`story:oci-workload-takes-the-image-config`); `exec.user-mapping`
  (`story:machine-proves-a-rootless-oci-run`).

## Domain relations

No ess/1 document of this repository declares a run, an image's kind or a top.

- Image -> kind, one-to-one, set when the image is published and never changed. ADR 0059 decision
  2 names an OCI image by its manifest digest and an archive by its bytes (D-a).
- Run -> writable top, one-to-one. The run owns it, it exists from the spawn to the end of the
  run, and a new run of the same workload gets a new top. Inferable from the per-run tmpfs `/tmp`
  (`crates/substrate-host/src/process.rs:3733`) and the per-run cgroup (ADR 0056 decision 6,
  `:142-145`).
- Writable top -> image tree, many-to-one, the tree read-only under every top (ADR 0059
  decision 7, `:94-101`).

## Tests stay fast

The argv, the mount-target rule, the kind, the stand-in proofs and the refusals are unit cases,
each well under 1 s, in the gate test step under cargo-nextest, which kills a test at 60 s
(`.config/nextest.toml`). The step keeps its 120 s budget. The real runs are cases of two
functions of the delegated lane, each against its own daemon. Their deadlines:

- every poll reads every 100 ms up to 5 s;
- the policy-restart case waits for the second restart, 1,000 ms and 2,000 ms of back-off plus
  at most 3 s, so 6 s;
- the memory case uses `memory.max` 32 MiB;
- the relaunch case uses the existing 10 s of `WORKLOAD_RELAUNCH_DEADLINE`.

`runtime_clean_room_supervises_workloads` asserts its elapsed time under 60 s already.
`runtime_clean_room_runs_on_images` gains the same assertion (§ 11 item 4), because the delegated
lane's `cargo test` kills nothing. Each case is timed before it is added, and a case over 5 s is
named in the change.

The proof of `image.writable-top` adds two throwaway runs to each daemon open that proves
`image.oci`. Daemon opens in tests pay it, so the open is timed before and after the change.

## Acceptance

A run on an OCI image published on `0.36.0` or later (or uploaded again) writes anywhere in its
root, and after the run nothing of those writes is left on the host or in the next run. Without
the fact, no run on such an image starts. A run on an archive image is unchanged. So is a run on
an OCI image published before `0.36.0`: it reads `archive` and keeps the read-only view.

**Red on the predecessor, for every item but those marked regression guard.** The predecessor is
main with `story:workload-spec-names-its-user-and-stop` merged, bundle `0.35.0`. On it:

- bundle `0.35.0` declares no `image.writable-top`, and its facts object is closed
  (`additionalProperties: false`, `schemas/capability.json`);
- no refusal `image.writable-top-unserved` exists;
- no kind is recorded;
- the view of every image is the read-only descriptor view, so a write to the root fails and a
  mount target absent beneath an OCI tree entry is refused;
- `IMAGE_PROGRAM` has none of `seq`, `write`, `rm`, `mkdir`, `absent` and `fill`, and answers
  each with exit 2;
- there is no `0.36.0` source.

Regression guards, green on the predecessor and outside that claim: § 1 item 2, § 2 items 7 and
8, § 3 items 3 and 6, § 4 item 5, § 9 item 3, § 10 item 10.

*Runner line:* each delegated case prints `<line>: executed`, its line an entry of
`IMAGE_DELEGATED_NAMES` or `WORKLOAD_DELEGATED_NAMES`, and `scripts/delegated-lane.sh` requires
it. No case of this story prints an `ABSENT (` line. Both functions assert that the snapshot
states `image.writable-top`, as `check_confined_oci_images` asserts `image.oci`
(`runtime_vectors.rs:10362`), so a delegated host without the overlay fails the lane. Image *W*
is the OCI image the workloads function uploads: `bin/probe`, `etc/os-release` and an empty
`var/` in its lower layer, a second layer above it, and no `etc/hosts`.

### 1. The fact

1. Delegated: `GET /v1/machine` states `image.writable-top` true. Runner line `runtime images
   writable-top fact`.
2. Regression guard, green on the predecessor and outside the red claim: portable lane,
   `runtime_clean_room_runs_on_images`: the snapshot states no `image.writable-top`.
3. Host unit `writable_top_is_withheld_where_bubblewrap_refuses_tmp_overlay`: the stand-in is
   a POSIX sh script that exits 1 when its argv holds `--tmp-overlay`. With it, the proof answers
   false and the facts the probe derives hold no `image.writable-top`
   (the withheld path; ADR 0059 decision 9).
4. Host unit `writable_top_is_withheld_where_the_run_proves_nothing`: with a stand-in that
   exits 0 and writes nothing, the facts hold no `image.writable-top`.
5. Host unit `writable_top_is_withheld_without_image_oci`: where `image.oci` is not proved, the
   facts hold no `image.writable-top`.
6. SDK unit `machine_writable_top_reads_the_fact`: `Machine::writable_top()` is true on a
   snapshot with the fact and false on one without it.

### 2. The kind (D-a)

1. Store unit `an_images_row_from_before_the_kind_reads_archive`: the store opens a file whose
   `images` table has the columns of `crates/substrate-store/src/images.rs:57-71` and one
   `available` row, and the row reads kind `archive`.
2. Daemon unit `an_oci_complete_records_kind_oci`: after an OCI upload completes, its row reads
   kind `oci`.
3. Daemon unit `an_archive_complete_records_kind_archive`: after an archive upload completes, its
   row reads kind `archive`.
4. Host unit `a_published_oci_tree_holds_kind_oci_after_the_store_reopens`: a hold on an OCI
   tree, taken from a store opened again on the same directory, answers `oci`.
5. Host unit `a_tree_without_a_kind_record_holds_archive`: a hold on a tree published with no
   kind record answers `archive`.
6. Host unit `a_complete_of_kind_oci_on_a_tree_without_a_record_records_oci`: after that
   complete, a hold on the tree answers `oci`.
7. Regression guard, green on the predecessor and outside the red claim: daemon unit
   `a_record_from_before_the_kind_runs_without_writable_top`. The store opens a file whose
   `images` table has the columns of `crates/substrate-store/src/images.rs:57-71` and one
   `available` row. The snapshot has `workload.supervised`, `image.archive` and `image.oci` but
   no `image.writable-top`. A deploy on that row is accepted and dispatched, not refused
   `image.writable-top-unserved`.
8. Regression guard, green on the predecessor and outside the red claim: host unit
   `a_tree_without_a_kind_record_gets_the_descriptor_view`: the argv of a start on a tree with
   no kind record has one `--ro-bind-fd` or `--symlink` per top-level entry, and neither
   `--overlay-src` nor `--tmp-overlay`.

### 3. The view

1. Host unit `an_oci_tree_is_the_lower_layer_of_a_private_top`: the argv of a start on an OCI
   hold holds `--overlay-src <the tree's path> --tmp-overlay /` and no `--ro-bind-fd` of a tree
   entry.
2. Host unit `the_fixed_mounts_come_after_the_top`: in that argv, `--proc /proc`, `--dev /dev`
   and `--tmpfs /tmp` come after `--tmp-overlay /`.
3. Regression guard, green on the predecessor and outside the red claim: host unit
   `an_archive_tree_keeps_its_descriptor_view`: the argv of a start on an archive hold holds one
   `--ro-bind-fd` or `--symlink` per top-level entry and neither `--overlay-src` nor
   `--tmp-overlay`.
4. Host unit `an_absent_mount_target_beneath_an_oci_tree_entry_is_made_on_the_top`: on an OCI
   view, a file target `/etc/hosts` whose tree has `/etc` and no `/etc/hosts` is not refused.
5. Host unit `a_mount_target_through_a_link_of_an_oci_tree_is_refused`: on an OCI view, a target
   reached through a symbolic link of the tree is `image.mount-target-absent`.
6. Regression guard, green on the predecessor and outside the red claim: host unit
   `an_absent_mount_target_beneath_an_archive_tree_entry_is_refused`: on an archive view, the
   target of item 4 is `image.mount-target-absent`.

### 4. An exec (D-b)

On the two-layer OCI image of `check_confined_oci_images`:

1. Delegated: an exec of `probe seq "write /etc/written one" "cat /etc/written"` exits 0 with
   stdout `one`. Runner line `runtime images oci exec writes to its top`.
2. Delegated: a second exec on the same image, of
   `probe seq "absent /etc/written" "write /etc/written two" "cat /etc/written"`, exits 0 with
   stdout `absent /etc/written` then `two`. Runner line `runtime images oci exec starts from the
   tree`.
3. Delegated: after both, `tree_digest` of the tree in the store equals its value taken right
   after the image was published. Runner line `runtime images oci exec leaves the tree`.
4. Delegated: on the archive image of `check_confined_images`, an exec of
   `probe write /etc/written one` exits 3. Runner line `runtime images archive root stays
   read-only`. It is red on the predecessor only through the verb, which exits 2 there.
5. Regression guard, green on the predecessor and outside the red claim: the delegated lane
   still prints `runtime images oci-layers: executed` and `sdk oci image delegated: executed`.
   Both run on an OCI image and now need the fact.

### 5. A workload writes to its top

One workload on *W*, `restart: never`, of `probe seq "write /etc/written one" "rm
/etc/os-release" "mkdir /var/new" "write /var/new/file two" "cat /etc/written" "absent
/etc/os-release" "cat /var/new/file" "say wrote"`:

1. Delegated: its log holds the stdout line `one`. Runner line `runtime workloads oci top writes
   beside the tree`.
2. Delegated: its log holds `absent /etc/os-release`. Runner line `runtime workloads oci top
   removes a tree file`.
3. Delegated: its log holds `two`. Runner line `runtime workloads oci top makes a new directory`.
4. Delegated: after its stop, `tree_digest` of *W*'s tree equals its value before the deploy.
   Runner line `runtime workloads oci top leaves the tree`.
5. Delegated: after its stop, no path ending in `etc/written` or `var/new/file` exists under the
   daemon's data directory or the image store. Runner line `runtime workloads oci top leaves no
   file`.

### 6. The top is gone at each end

The marker program is `probe seq "absent /marker" "write /marker one" "say marked"`. It prints
`marked out` only after `absent` found no `/marker` and the write succeeded. A run that finds
`/marker` prints `present /marker` and exits 5. On a read-only root the write exits 3. So a bare
absence cannot pass.

1. Delegated: a workload on *W* of the marker program logs `marked out`, is stopped through the
   stop route, then started through the start route. Within 5 s of the start its log holds a
   second `marked out` line. Runner line `runtime workloads oci top gone at a stop`.
2. Delegated: an `always` workload on *W* of `probe seq "absent /marker" "write /marker one"`
   reads `restarts` of at least 2 within 6 s. Its second run has then ended. Runner line
   `runtime workloads oci top gone at a policy restart`.
3. Delegated: at that read, its `last_exit.code` is 0, not 5. Runner line `runtime workloads oci
   policy restart finds no marker`.
4. Delegated, `check_workload_relaunch`: a workload on *W* of the marker program, deployed before
   the first daemon is killed, reads `running` with `applied.run` 2 on the second daemon. Within
   `WORKLOAD_RELAUNCH_DEADLINE` its log holds `marked out`. The ring is the second daemon's (§
   Found), so the line is the relaunched run's. Runner line `runtime workloads oci top gone at a
   daemon restart`.

### 7. The top is charged to `memory.max`

The § Found probe answered this outside the daemon. These items check it through the daemon.

1. Delegated: a workload on *W* with `limits.memory_bytes` 33,554,432, `restart: never`, of
   `probe fill /big 64` reads `exited` within 5 s with `last_exit.cause: limit`. Runner line
   `runtime workloads oci top charged to memory.max`.
2. Delegated: its log holds no `filled 32` line. Thirty-two lines would mean 32 MiB in the top
   under a 32 MiB bound, which a charged top cannot hold. Runner line `runtime workloads oci top
   bounded by memory.max`.

### 8. A mount target over the top (ADR 0059 decision 8)

1. Delegated: a deploy on *W* with `aperture: "agent"` (the function's local endpoint) of
   `probe cat /etc/hosts` answers 201, as every accepted deploy does (`deploy_workload`,
   `runtime_vectors.rs:10832-10837`; `crates/substrate-daemon/src/app/workloads.rs:714`). The
   predecessor answers 422 `image.mount-target-absent`,
   because *W* has `/etc` and no `/etc/hosts`. Runner line `runtime workloads oci aperture target
   made on the top`.
2. Delegated: that workload ends with `last_exit.code` 0, and its log holds at least one stdout
   line. The tree has no `/etc/hosts`, so the line is the aperture's. Runner line
   `runtime workloads oci aperture hosts read`.

### 9. Without the fact, no read-only fallback

Each daemon unit runs on a snapshot with `workload.supervised`, `image.archive` and `image.oci`
and without `image.writable-top`, and on an image row of kind `oci` unless it names another.

1. Daemon unit `a_deploy_on_an_oci_image_without_writable_top_is_unserved`: the deploy answers
   501 `image.writable-top-unserved` at address `image`, its operation is recorded refused, and
   the fake driver's start count stays 0.
2. Daemon unit `an_exec_on_an_oci_image_without_writable_top_is_unserved`: an exec start answers
   the same, recorded refused, with no dispatch.
3. Regression guard, green on the predecessor and outside the red claim: daemon unit
   `a_deploy_on_an_archive_image_without_writable_top_runs`: the same deploy on an image row of
   kind `archive` is accepted and dispatched. On the predecessor the row has no kind, and the
   test inserts it as the predecessor does.
4. Daemon unit `a_session_on_an_oci_image_without_writable_top_is_unserved`: a session start
   answers the same, with no dispatch.
5. Daemon unit `a_start_on_an_oci_image_without_writable_top_is_unserved`: the start route on a
   `stopped` workload answers 501 `image.writable-top-unserved`, the record reads as before, and
   the fake driver's start count stays 0.
6. Daemon unit `a_restart_on_an_oci_image_without_writable_top_is_unserved`: the restart route on
   a `running` workload answers the same, the record reads as before, and the fake driver's stop
   count stays 0.
7. Daemon unit `a_relaunch_on_an_oci_image_without_writable_top_fails`: reconciliation of a
   record with desired `running` ends it `failed` with `last_exit.cause: start-failed`. Its
   `workload.failed` event carries `refusal: image.writable-top-unserved`, and the fake driver's
   start count stays 0.
8. Host unit `a_spawn_on_an_oci_tree_without_writable_top_is_refused`: the stand-in logs its
   invocations. With it, `prepare_image` on an OCI hold, with facts that lack the fact, answers
   `image.writable-top-unserved`. The stand-in is never invoked. Every spawn passes this check,
   a restart by policy included.

### 10. The bundle

1. `cargo xtask check-bundles 0.36.0` exits 0. On the predecessor it fails: no such source or
   bundle.
2. Its `bundle.json` names `0.35.0` as predecessor. Should another bundle take `0.36.0` first,
   this story is revised to the next number before its implementation starts.
3. That `bundle.json` states `adds_routes: 0`.
4. Checker case `a_writable_top_fact_other_than_const_true_is_reported` in
   `xtask/src/bundle/writable_top.rs`: a `0.36.0` `schemas/capability.json` whose
   `image.writable-top` is missing or not `const: true` is reported.
5. `0.36.0`'s `refusals.json` holds `image.writable-top-unserved` with status 501 and class
   `unserved`.
6. `0.36.0` holds the HTTP vector
   `vectors/http/exec-start-on-an-oci-image-without-writable-top-is-unserved.json`, whose
   expected answer is that of § 9 item 2.
7. Checker case `a_writable_top_refusal_row_removed_is_reported`: `check-bundles 0.36.0` exits 1
   when the refusal row of item 5 is removed.
8. Checker case `a_writable_top_refusal_vector_removed_is_reported`: `check-bundles 0.36.0` exits
   1 when the vector of item 6 is removed.
9. `scripts/gate.sh` ends its `check-bundles` list with `0.36.0`.
10. Regression guard, green on the predecessor and outside the red claim: `bash scripts/gate.sh`
   exits 0 with every released bundle byte for byte unchanged.

### 11. The lane

1. `scripts/delegated-lane.sh` requires every runner line of § 1 item 1 and §§ 4 to 8. Its
   `: ABSENT (` rule (`:872-875`) is unchanged.
2. `DELEGATED_CASES` and `PORTABLE_CASES` move by the counts added, and the lane's sum assertion
   (`:997-1015`) holds.
3. `IMAGE_DELEGATED_NAMES` and `WORKLOAD_DELEGATED_NAMES` hold every runner line of this story.
4. `runtime_clean_room_runs_on_images` reads an `Instant` at its first line and asserts less than
   60 s before it returns. It prints `runtime images elapsed <ms>`, which the lane requires.
5. `.github/workflows/release-lanes.yml`: the confinement job builds bubblewrap 0.11.2 from the
   tarball and sha256 that `Dockerfile:50-51` pins, and installs it at `/usr/bin/bwrap`, the path
   the job's AppArmor profile names, in place of apt's package.
6. The confinement job's version line (`release-lanes.yml:113`) reads `bubblewrap 0.11.2`.
7. The confinement lane on the forge exits 0, with every runner line of item 1 executed.

## Before implementation

A probe, before any other code. A `workflow_dispatch` run of the confinement job is made with
the bubblewrap of § 11 item 5 and one throwaway step that runs
`bwrap --unshare-user --disable-userns --overlay-src <dir> --tmp-overlay / ...` and writes a file
through the top. It is recorded in § Found by a revision of this story. Whether an overlay in a
user namespace works on that VM is not yet probed. If it does not, implementation stops, and the
choice between a named lane exemption and a workstation-only record goes to the operator. § 11
item 7 is not weakened.

## Depends on

- `story:oci-image-received-as-blobs-by-digest`: the OCI image and `image.oci`.
- `story:host-driver-supervised-workload`: the workload family and the relaunch.
- `story:a-workload-restarts-by-policy-and-ends-with-its-lease`: `always` and the back-off of
  § 6.
- `story:workload-spec-names-its-user-and-stop`: bundle `0.35.0`, the predecessor.
- ADR 0059 accepted.
- The probe of § Before implementation.
