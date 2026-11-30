---
format: aep.planning-md/3
id: story:per-run-secret-value-at-a-file-path
kind: story
status: draft
title: A start puts a per-run secret value at a read-only file path in the view of the run
summary: 'An optional path on secret_values: the value as a 0400 file from its sealed memfd by --ro-bind-data, in run memory only; fact exec.secret-files.'
owner: substrate
relations:
- decomposes: epic:oci-image-runs-rootless-on-the-host-driver
- depends_on: story:a-start-delivers-a-per-run-secret-value
- depends_on: story:oci-run-writes-to-a-private-top-removed-at-its-end
- depends_on: story:sdk-drives-workload-routes
scope:
- confidence: cited
  path: crates/b10x-substrate-sdk/src/lib.rs
- confidence: cited
  path: crates/b10x-substrate-sdk/src/model.rs
- confidence: cited
  path: crates/substrate-daemon/tests/runtime_vectors.rs
- confidence: cited
  path: crates/substrate-host/src/memfd.rs
- confidence: cited
  path: crates/substrate-host/src/probe.rs
- confidence: cited
  path: crates/substrate-host/src/process.rs
- confidence: cited
  path: crates/substrate-host/src/secrets.rs
- confidence: cited
  path: crates/substrate-wire/src/lib.rs
- confidence: cited
  path: scripts/delegated-lane.sh
- confidence: cited
  path: scripts/gate.sh
revision: 3
---
# Story: a start puts a per-run secret value at a read-only file path in the view of the run

## Where the requirement comes from

Item 2 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
epic `container-runtime`, outcome 4: "a secret with every key is delivered at start"): an image
built elsewhere reads its secrets from files, so the run gets the files the caller hands in. The
stakeholder is the session that maintains `weft`. Decided by
`architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver` (accepted,
D7 = A), decision 8, which amends ADR 0058 for this one member.

## Found

- `secret_values: [{slot, fd, value}]` reaches the run as a sealed memfd at a descriptor, named
  by `SUBSTRATE_SECRET_SLOTS`, and "no file the run can see by path"
  (`adr/0058-a-start-carries-a-per-run-secret-value-held-in-memory.md:132`). An unmodified image
  does not read a descriptor.
- A workload value lives in memory for the life of the workload, and a policy restart gets the
  same value (`adr/0058-a-start-carries-a-per-run-secret-value-held-in-memory.md:90`). A retry
  whose request differs is `operation.request-conflict` (409), detected by a hash at admission
  (`:73-78`).
- Without `exec.secret-values` a start naming `secret_values` is `exec.secret-values-unserved`
  (501) (`:97-100`), so a refusal of this story's member is reached only where that fact is
  published.
- The driver already puts bytes from a descriptor at a view path with `--perms 0555
  --ro-bind-data` (`crates/substrate-host/src/exec_gate.rs:485`).
- A mount beneath a tree entry of a read-only view needs its target in the tree, else
  `image.mount-target-absent` (`crates/substrate-host/src/image/view.rs:14-18`); `/proc`, `/dev`,
  `/tmp`, `/workspace` and the other fixed mounts come after the image (ADR 0055 decision 7).

## Outcome

An entry of `secret_values` on a workload spec, an exec start or a session start may name an
absolute `path`. The run then finds the value at that path, as a read-only file of mode `0400`
owned by the id it runs as, put there from the sealed memfd by `--ro-bind-data`, and also at its
descriptor, as ADR 0058 delivers it. The value is in no file of the host, no argument, no
environment variable, no record, event, log or error. The applied record echoes `{slot, fd, path}`,
and the retry hash covers `path`. A parent directory the tree lacks is made on the private top of
an OCI workload run. On a view without a top (an exec, a session, a tar image), it is
`image.mount-target-absent`, as today. The fact `exec.secret-files` is published only where a
throwaway run read a value at its path. Without it, a start naming `path` is
`exec.secret-files-unserved` (501). `Machine` gains one accessor, `secret_files()`, for the fact.

## Scope

- `crates/substrate-host/src/secrets.rs`, `memfd.rs`, `process.rs`: the bind at the path, with the
  bind helper of `crates/substrate-host/src/exec_gate.rs:480-488` as its model.
- `crates/substrate-host/src/probe.rs`: the throwaway run and the fact.
- `crates/substrate-wire/src/lib.rs` and the successor bundle (`xtask/bundle-source/<next>/`,
  `contracts/substrate-wire/<next>/`): the optional `path`, the applied echo, the fact, the
  refusals `exec.secret-files-unserved` (501) and `exec.secret-file-path-invalid` (422: relative,
  `..`, beneath `/proc`, `/dev` or a fixed mount, or two entries at one path), each with a vector.
- `crates/b10x-substrate-sdk/src/lib.rs`, `model.rs`: the exec and session builders and the
  workload builder of `story:sdk-drives-workload-routes` take `path`; `Machine::secret_files()`.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: the workload function of the delegated lane;
  `IMAGE_PROGRAM` (`:9633-9655`) gains `mode <path>` (prints the octal mode) and `fdcat <n>`
  (prints what descriptor `n` holds), and uses the `write` verb of
  `story:oci-run-writes-to-a-private-top-removed-at-its-end`.
- `scripts/delegated-lane.sh`: the new required lines. `scripts/gate.sh`: the successor bundle in
  the `check-bundles` list (`:134`).

## Domain relations

No ess/1 document of this repository declares a secret value or a run.

- Run -> secret file, one-to-many, at most `MAX_SECRET_SLOTS` (8) shared with slots; the value is
  held in memory for the life of the workload and is put again at each run. Decided in accepted
  ADR 0058, decisions 2 and 6, and the accepted architecture decision record, decision 8 (no ess/1
  document, no code yet).

## Tests stay fast

The path rules and the fact admission are unit cases in the gate test step. The real runs are
cases in the workload function of the delegated lane. Like the proof of ADR 0058, the leak case
searches the bytes the daemon answered and the files under its state directory and the clean-room
temporary directory for the value. The restart case waits the first back-off of 1,000 ms. The
function starts its daemon once and stays under the 60 s per-test bound; each case is timed before
it is added, and the test step stays within its 120 s budget.

## Acceptance

A value handed in at a start is readable at its path inside the run and nowhere on the host. Each
item is red today: `secret_values` takes no `path`.

1. Delegated lane: a workload on an OCI image with `secret_values` `[{slot: "db", fd: 5, value:
   "s3cr3t-value", path: "/etc/secrets/db"}]` reads `s3cr3t-value` at `/etc/secrets/db` and also
   at descriptor 5, finds the file mode `0400`, and a write to it fails. The image holds `/etc`
   and no `/etc/secrets`, so the parent is made on the top. The applied record echoes `{slot: "db",
   fd: 5, path: "/etc/secrets/db"}`. The runner prints `runtime workloads secret file: executed`.
2. After a restart by policy the next run reads the same value at the path. After the run ends,
   `s3cr3t-value` is in no byte of the daemon's responses and events read during the case, its log
   ring, the files under its state directory, or the clean-room temporary directory. A retry of
   the deploy with the same operation id and another `path` is `operation.request-conflict`.
3. A relative path, a path with `..`, `/proc/x`, `/dev/x`, `/workspace/x`, and two entries at one
   path are each `exec.secret-file-path-invalid` before dispatch, compared with their vectors.
   Delegated lane: an exec on a tar image that holds `/etc` and no `/etc/secrets`, with an entry at
   `/etc/secrets/db`, is `image.mount-target-absent` naming the path (a parent beneath a tree entry
   of a read-only view; ADR 0055 decision 7).
4. A unit case of the start admission: a snapshot with `exec.secret-values` and without
   `exec.secret-files` refuses a start naming `path` `exec.secret-files-unserved` (501), compared
   with its vector. `Machine::secret_files()` is true on the delegated lane and false on the
   portable lane.
5. `scripts/delegated-lane.sh` requires the line of item 1, and `bash scripts/gate.sh` exits 0 with
   the successor bundle in its `check-bundles` list.

## Depends on

`story:a-start-delivers-a-per-run-secret-value` (the member and the memfd),
`story:oci-run-writes-to-a-private-top-removed-at-its-end` (the top that holds a missing parent),
`story:sdk-drives-workload-routes` (the workload builder this story extends), and the accepted
architecture decision record, carried by a numbered ADR under `adr/` before code (invariant 8).
