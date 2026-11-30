---
format: aep.planning-md/3
id: story:oci-run-writes-to-a-private-top-removed-at-its-end
kind: story
status: draft
title: A run on an OCI image writes to a private top over its read-only layers, removed when the run ends
summary: 'An overlay root: the published tree read-only below, a tmpfs top charged to memory.max, gone at stop, exit, restart and daemon restart; fact image.writable-top.'
owner: substrate
relations:
- decomposes: epic:oci-image-runs-rootless-on-the-host-driver
- depends_on: story:oci-image-received-as-blobs-by-digest
- depends_on: story:host-driver-supervised-workload
revision: 1
---
# Story: a run on an OCI image writes to a private top over its read-only layers, removed when the run ends

## Where the requirement comes from

Item 2 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
story `container-runtime-adapter`, outcome items 1 and 2): a workload runs "in its own writable
root filesystem", and a stop "removes its writable root". The stakeholder is the session that
maintains `weft`. Decided by
`architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver`, decision 7
and its question Q1 (default A, a tmpfs top).

## Found

- The view binds each top-level entry of the tree read-only by descriptor. Bubblewrap creates the
  mount points on its own tmpfs, "which the tree itself, read-only, could not hold"
  (`crates/substrate-host/src/image/view.rs:3-8`). Only `/tmp` and the fixed mounts are writable.
- A mount beneath a tree entry needs its target in the tree, else `image.mount-target-absent`
  (`crates/substrate-host/src/image/view.rs:14-18`).
- A run has a cgroup of its own with `memory.max` and `memory.swap.max` 0
  (`adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md:130`).

## Outcome

The root of a workload run on an OCI image is an overlay. The tree is its read-only lower layer, and the
top is a tmpfs in the mount namespace of the run, charged to the run's memory cgroup. The run
can create, change and remove any path of its root. The tree is never changed, and the top is gone
when the run ends: by a stop, an exit, a restart by policy, a lease expiry or a daemon restart. A
second run of the same image starts from the tree as published. The fact `image.writable-top` is
published only where a throwaway run wrote to its top and the top was gone after it. Without the
fact, a workload on an OCI image is refused by name and never falls back to a read-only root. An
exec on an OCI image keeps the read-only view of `story:oci-image-received-as-blobs-by-digest`.

## Scope

- `crates/substrate-host/src/image/view.rs`: the overlay view for an OCI tree (`--overlay-src`
  on the published tree, `--tmp-overlay /`), the fixed mounts after it.
- `crates/substrate-host/src/probe.rs`: the throwaway run and the fact.
- `crates/substrate-wire/src/lib.rs` and the successor bundle: the fact, the refusal
  `image.writable-top-unserved` (501) and its vector.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: the workload function of both lanes.

## Domain relations

No ess/1 document of this repository declares a run or its top.

- Run -> writable top, one-to-one; the run owns it, it exists from before the spawn to the end of
  the run, and a new run of the same workload gets a new top. Inferable (inferred from the per-run
  `/tmp` tmpfs and the per-run cgroup named by a run counter,
  `crates/substrate-host/src/process.rs` and ADR 0056 decision 6; removal at stop stated by the
  requester; no ess/1 document declares it).
- Writable top -> image tree, many-to-one, the tree read-only under every top. Inferable (inferred
  from the read-only published tree, `crates/substrate-host/src/image.rs:5-7`).

## Tests stay fast

The argument vector of the overlay view is a unit case on a built command line, in the gate test
step. The real run is one case in the workload function of the delegated lane, on the in-memory
OCI image of the OCI story. Where the kernel or bubblewrap refuses an overlay in a user namespace
(the hosted runner), the case prints `ABSENT (<cause>)`, `scripts/delegated-lane.sh` names it in
its one line of absent cases, and the evidence is a workstation run of the lane. The case is timed
before it is added.

## Acceptance

A run on an OCI image writes anywhere in its root, and after the run nothing of those writes is
left on the host or in the next run:

1. Delegated lane: a workload writes `/etc/written`, removes `/etc/os-release` and creates
   `/var/new/file`, and reads all three changes back. After a stop, the published tree is byte for
   byte unchanged (a digest of the tree on the host), and no file the run wrote exists under the
   state directory of the daemon.
2. With `restart: always`, a program that writes `/marker` and exits 0 finds no `/marker` in its
   next run.
3. A run that writes more than its `memory.max` to its root is ended with `last_exit.cause:
   limit`, and the host has no file of it.
4. Portable lane: `image.writable-top` is absent, and a workload on an OCI image is refused
   `image.writable-top-unserved` before dispatch, compared with its vector.
5. `bash scripts/gate.sh` exits 0.

## Depends on

`story:oci-image-received-as-blobs-by-digest`, `story:host-driver-supervised-workload`, and the
acceptance of the architecture decision record.
