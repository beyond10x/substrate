---
format: aep.planning-md/3
id: story:workload-spec-names-its-user-and-stop
kind: story
status: draft
title: A workload spec names the id its run is mapped to and the signal and grace that stop it
summary: Optional user {uid, gid} as the one mapped id and stop {signal, grace_ms} bounded by MAX_WORKLOAD_STOP_GRACE_MS (300,000), on any image, tar included.
owner: substrate
relations:
- decomposes: epic:oci-image-runs-rootless-on-the-host-driver
- depends_on: story:host-driver-supervised-workload
scope:
- confidence: cited
  path: crates/substrate-daemon/tests/runtime_vectors.rs
- confidence: cited
  path: crates/substrate-wire/src/lib.rs
- confidence: cited
  path: scripts/delegated-lane.sh
- confidence: cited
  path: scripts/gate.sh
revision: 4
---
# Story: a workload spec names the id its run is mapped to and the signal and grace that stop it

## Where the requirement comes from

Item 2 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
story `container-runtime-adapter`, outcome items 1 to 3): a supervised process runs as the user
the caller or the image names, and stops with a grace period. The stop rule of weft names a grace,
90 s when it names none (`weft` `product/cloud/crates/weft-platform/src/node.rs:387-405`). The
stakeholder is the session that maintains `weft`. Decided by
`architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver` (accepted,
D7 = A), decision 5 (`user: {uid, gid}` on the spec) and decision 6 (the stop signal and a grace
bounded by a wire constant). Neither member is specific to an OCI image: both apply to a workload on
a tar image, so this story needs no OCI story. `story:oci-workload-takes-the-image-config` fills
them from an image config.

## Found

- A stop waits "the grace interval", which no spec member names
  (`adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md:120`). A host
  process waits a fixed `PROCESS_STOP_GRACE_MS` of 10,000 (`crates/substrate-wire/src/lib.rs:3100`).
- The run maps one id, that of the daemon (`--unshare-user --disable-userns`,
  `crates/substrate-host/src/process.rs:77`); no `--uid` or `--gid` is passed. ADR 0056 names the
  mapped uid an inferred point (I9).
- Under `--disable-userns` a run started with `--uid N` reads `N N 1` in its own
  `/proc/self/uid_map`; the daemon's uid appears only in the host-side `/proc/<pid>/uid_map` of that
  run (bubblewrap 0.13.0, probed by the acceptance critic on 2026-11-30).
- The applied record of a run carries its `cgroup` (`crates/substrate-daemon/tests/runtime_vectors.rs:1359`),
  which a test reads to find the run's pids on the host.

## Outcome

A workload spec may name `user: {uid, gid}`, each an integer from 0 to 4,294,967,294. The run is
then started with bubblewrap `--uid` and `--gid`: it sees that one uid and gid, each mapped to the
daemon's, in one line of length 1. Without `user` the run keeps the daemon's own id, as today.
A spec may name `stop: {signal?, grace_ms?}`. The signal is one of `SIGTERM`, `SIGINT`, `SIGQUIT`,
`SIGHUP`, `SIGUSR1` and `SIGUSR2`, default `SIGTERM`. The grace runs from 0 to
`MAX_WORKLOAD_STOP_GRACE_MS` (300,000). Its default is `WORKLOAD_STOP_GRACE_MS`, the constant
`story:host-driver-supervised-workload` introduces as the grace of every stop before this member
exists; this story refers to it and does not define it. A stop delivers the signal to the cgroup,
waits the grace, then `cgroup.kill`s it (ADR 0056 decision 5). The applied record states the user
and the stop it applied. A value out of its range is `request.schema-invalid` (422), step 1 of
ADR 0056 decision 10.

## Scope

- The workload module of the host crate (`story:host-driver-supervised-workload`): the spawn passes
  `--uid` and `--gid`; the stop takes the signal and the grace.
- `crates/substrate-wire/src/lib.rs` and the successor bundle (`xtask/bundle-source/<next>/`,
  `contracts/substrate-wire/<next>/`): optional `user` and `stop` on the workload spec and the
  applied record, `MAX_WORKLOAD_STOP_GRACE_MS`, the vectors of their `request.schema-invalid`
  cases. `WORKLOAD_STOP_GRACE_MS` is already on the wire from
  `story:host-driver-supervised-workload`'s bundle; this story only names it as the default.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: two cases in the workload function of the
  delegated lane, shape cases on the portable lane; `IMAGE_PROGRAM` (`test-support/image_archive.rs`)
  gains `trap <signal>` (prints `got <signal>` on that signal and exits 0) and `ignore <signal>`
  (sleeps with the signal ignored).
- `scripts/delegated-lane.sh`: the two new required lines. `scripts/gate.sh`: the successor bundle
  in the `check-bundles` list (`:134`).

## Domain relations

No ess/1 document of this repository declares a workload or its user.

- Workload -> mapped id, one-to-one per run: the spec's `user`, else the daemon's id. Decided in
  the accepted ADR, decision 5 (no ess/1 document, no code yet).
- Workload -> stop rule, one-to-one: the spec's `stop`, else `SIGTERM` and
  `WORKLOAD_STOP_GRACE_MS`. Decided in the accepted ADR, decision 6.

## Tests stay fast

The bounds are shape cases on the portable lane and unit cases, each well under 1 s, in the gate
test step. The two real runs are cases of the workload function of the delegated lane on the tar
image of that function. The grace case uses 200 ms, the signal case a grace of 2,000 ms that the
program ends well within. The function starts its daemon once and stays under the 60 s per-test
bound; each case is timed before it is added, and the test step stays within its 120 s budget.

## Acceptance

A workload on a tar image runs as the id its spec names and stops by the signal and grace its spec
names. Each item is red today: the members do not exist, so a spec naming them is
`request.schema-invalid`.

1. Delegated lane: a workload on a tar image with `user: {uid: 4321, gid: 4321}` reads `Uid:` and
   `Gid:` of 4321 in `/proc/self/status` and one line `4321 4321 1` in `/proc/self/uid_map`. The
   test reads `/proc/<pid>/uid_map` on the host for a pid in `cgroup.procs` of the run's
   `applied.cgroup`, and finds one line `4321 <daemon uid> 1`. The runner prints `runtime workloads
   user maps one id: executed`.
2. Delegated lane: a workload running `trap SIGINT` with `stop: {signal: "SIGINT", grace_ms: 2000}`
   is stopped; its log ring holds `got SIGINT`, and it ends `stopped` with `last_exit.cause: stop`.
   A workload running `ignore SIGTERM` with `stop: {grace_ms: 200}` ends `stopped` with
   `last_exit.cause: stop` between 200 ms and 5 s after the stop, and its cgroup holds no process.
   The runner prints `runtime workloads stop signal and grace: executed`.
3. A spec without `user` and `stop` answers an applied record that names the daemon's uid and gid
   and `stop: {signal: "SIGTERM", grace_ms: 10000}`.
4. Portable lane, checked before the fact: `grace_ms` 300,001, a `uid` of 4,294,967,295 and a
   `signal` of `SIGKILL` are each `request.schema-invalid`, compared with their vectors.
5. `scripts/delegated-lane.sh` requires both lines of items 1 and 2, and `bash scripts/gate.sh` exits
   0 with the successor bundle in its `check-bundles` list.

## Depends on

`story:host-driver-supervised-workload` and the accepted architecture decision record, carried by
a numbered ADR under `adr/` before code (invariant 8).
