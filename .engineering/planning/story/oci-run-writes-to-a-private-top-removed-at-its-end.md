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
- depends_on: story:a-workload-restarts-by-policy-and-ends-with-its-lease
scope:
- confidence: cited
  path: crates/b10x-substrate-sdk/src/model.rs
- confidence: cited
  path: crates/substrate-daemon/tests/runtime_vectors.rs
- confidence: cited
  path: crates/substrate-host/src/image/view.rs
- confidence: cited
  path: crates/substrate-host/src/probe.rs
- confidence: cited
  path: crates/substrate-wire/src/lib.rs
- confidence: cited
  path: scripts/delegated-lane.sh
- confidence: cited
  path: scripts/gate.sh
revision: 3
---
# Story: a run on an OCI image writes to a private top over its read-only layers, removed when the run ends

## Where the requirement comes from

Item 2 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
story `container-runtime-adapter`, outcome items 1 and 2): a workload runs "in its own writable
root filesystem", and a stop "removes its writable root". The stakeholder is the session that
maintains `weft`. Decided by
`architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver` (accepted,
D7 = A), decision 7 and Q1 A (a tmpfs top bounded by `memory.max`).

## Found

- The view binds each top-level entry of the tree read-only by descriptor. Bubblewrap creates the
  mount points on its own tmpfs, "which the tree itself, read-only, could not hold"
  (`crates/substrate-host/src/image/view.rs:3-8`). Only `/tmp` and the fixed mounts are writable.
- A mount beneath a tree entry needs its target in the tree, else `image.mount-target-absent`
  (`crates/substrate-host/src/image/view.rs:14-18`).
- A run has a cgroup of its own with `memory.max` and `memory.swap.max` 0
  (`adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md:130`).
- A restart by policy waits `min(1,000 ms x 2^k, 60,000 ms)`, so the first restart comes after
  1,000 ms (ADR 0056 decision 5, `:115`). A lease of `MIN_LEASE_TTL_MS` (1,000) not renewed ends in
  a stop with reason `lease-expired` (`:79`, `:136`).
- ADR 0056 decision 10 answers `workload.unserved` (501) second, before any image check (`:173`),
  so the portable lane never reaches an image refusal of a workload.
- Bubblewrap 0.13.0 on a workstation accepted `--unshare-user --disable-userns --overlay-src /usr
  --tmp-overlay /` (probed by the acceptance critic, 2026-11-30); a write through it is not proved.

## Outcome

The root of a workload run on an OCI image is an overlay. The tree is its read-only lower layer,
and the top is a tmpfs in the mount namespace of the run, charged to the run's memory cgroup. The
run can create, change and remove any path of its root. The tree is never changed, and the top is
gone when the run ends: by a stop, an exit, a restart by policy or a lease expiry. A second run of
the same image starts from the tree as published. The fact `image.writable-top` is published only
where a throwaway run wrote to its top and the top was gone after it. Without the fact, a workload
on an OCI image is refused `image.writable-top-unserved` and never falls back to a read-only root.
An exec on an OCI image keeps the read-only view of `story:oci-image-received-as-blobs-by-digest`.
`Machine` gains one accessor, `writable_top()`, for the fact.

## Scope

- `crates/substrate-host/src/image/view.rs`: the overlay view for an OCI tree (`--overlay-src`
  on the published tree, `--tmp-overlay /`), the fixed mounts after it.
- `crates/substrate-host/src/probe.rs`: the throwaway run and the fact.
- The deploy admission of the workload module (`story:host-driver-supervised-workload`): the
  refusal at step 7 of ADR 0056 decision 10.
- `crates/substrate-wire/src/lib.rs` and the successor bundle (`xtask/bundle-source/<next>/`,
  `contracts/substrate-wire/<next>/`): the fact, the refusal `image.writable-top-unserved` (501)
  and its vector.
- `crates/b10x-substrate-sdk/src/model.rs`: `Machine::writable_top()`.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: the workload function of the delegated lane;
  `IMAGE_PROGRAM` (`:9633-9655`) gains `write <path> <text>`, `rm <path>`, `mkdir <path>`, `absent
  <path>` (exits 0 only when the path does not exist) and `fill <path> <bytes>`.
- `scripts/delegated-lane.sh`: the new required lines and the case in its one line of absent
  cases. `scripts/gate.sh`: the successor bundle in the `check-bundles` list (`:134`).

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

The argument vector of the overlay view and the admission refusal are unit cases, in the gate test
step. The real runs are cases of the workload function of the delegated lane on an in-memory OCI
image. The restart case waits for the first restart, 1,000 ms after the exit; the lease case uses
a lease of 1,000 ms; the memory case a `memory.max` of 32 MiB; each ends within 5 s. The function
starts its daemon once and stays under the 60 s per-test bound; each case is timed before it is
added, and the test step stays within its 120 s budget.

Host dependency: a kernel and a bubblewrap (0.11.0 or later, for `--overlay-src` and
`--tmp-overlay`) that allow an overlay in a user namespace. Where they do not (the hosted runner,
whose AppArmor gives a user namespace no capability), the probe withholds the fact and each case
prints `ABSENT (<cause>)`; `scripts/delegated-lane.sh` names it in its one line of absent cases,
and the evidence is a workstation run of the lane.

## Acceptance

A run on an OCI image writes anywhere in its root, and after the run nothing of those writes is
left on the host or in the next run. Each item is red today: a workload on an OCI image has no
writable root, and the fact and refusal do not exist.

1. Delegated lane, on a host with the dependency above: a workload writes `/etc/written`, removes
   `/etc/os-release` and creates `/var/new/file`, and reads all three changes back. After a stop,
   the published tree is byte for byte unchanged (a digest of the tree on the host), and no file
   the run wrote exists under the state directory of the daemon. The runner prints `runtime
   workloads oci writable top: executed`.
2. With `restart: always`, a program that checks `absent /marker`, writes `/marker` and exits 0 is
   restarted within 5 s (the first back-off is 1,000 ms), and its second run also finds no
   `/marker`; `restarts` is at least 1 and `last_exit.code` 0.
3. A workload with `lease_ttl` 1,000 that writes `/marker` and sleeps is stopped with reason
   `lease-expired`; a start of it then runs `absent /marker`, which exits 0.
4. A run with `memory.max` 32 MiB that writes 64 MiB to `/big` ends with `last_exit.cause:
   limit`, and no file of it is on the host.
5. A unit case of the deploy admission: a snapshot with `workload.supervised` and `image.oci` but
   without `image.writable-top` refuses a workload on an OCI image `image.writable-top-unserved`
   (501) before dispatch, compared with its vector. `Machine::writable_top()` is true on the
   delegated lane where the dependency holds, and false on the portable lane.
6. `scripts/delegated-lane.sh` requires the line of item 1 (or names it absent with its cause), and
   `bash scripts/gate.sh` exits 0 with the successor bundle in its `check-bundles` list.

## Depends on

`story:oci-image-received-as-blobs-by-digest`, `story:host-driver-supervised-workload`, and the
accepted architecture decision record, carried by a numbered ADR under `adr/` before code
(invariant 8).
