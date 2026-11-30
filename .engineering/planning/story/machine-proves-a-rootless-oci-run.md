---
format: aep.planning-md/3
id: story:machine-proves-a-rootless-oci-run
kind: story
status: draft
title: The machine states the single-id user mapping, and the SDK reads every fact of a rootless OCI run
summary: Fact exec.user-mapping from a probe run, and an SDK predicate over the facts a rootless OCI workload needs, so a client reports container isolation only when proved.
owner: substrate
relations:
- decomposes: epic:oci-image-runs-rootless-on-the-host-driver
- depends_on: story:oci-run-writes-to-a-private-top-removed-at-its-end
- informed_by: story:confinement-adapter-on-the-wire
- depends_on: story:sdk-drives-workload-routes
- depends_on: story:workload-spec-names-its-user-and-stop
- depends_on: story:host-driver-supervised-workload
scope:
- confidence: cited
  path: crates/b10x-substrate-sdk/src/model.rs
- confidence: cited
  path: crates/substrate-daemon/tests/runtime_vectors.rs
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
# Story: the machine states the single-id user mapping, and the SDK reads whether a rootless OCI workload is proved

## Where the requirement comes from

Item 4 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
story `container-runtime-adapter`, acceptance 3): the node reports `IsolationLevel::Container`
only when the daemon proves it. Today weft derives it from `exec.argv-only`, `exec.namespaces`,
`exec.cgroup-limits`, `exec.cgroup-kill` and `exec.no-egress`
(`weft` `product/cloud/crates/weft-platform/src/local/substrate.rs:411-437`). The stakeholder is
the session that maintains `weft`. Decided by
`architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver` (accepted,
D7 = A), decisions 1, 5 and 9, as corrected on 2026-11-30 (the outside id is read on the host).

## Found

- `NamespaceFacts` states which namespaces a run gets, and nothing states the user mapping
  (`crates/substrate-wire/src/lib.rs:5202-5209`). The probe publishes them
  (`crates/substrate-host/src/probe.rs:210`). That the mapped uid is the daemon's is inferred
  in design 38 § 16 (I9) and not proved.
- Under `--disable-userns` (`crates/substrate-host/src/process.rs:77`) a run started with `--uid N`
  reads `N N 1` in its own `/proc/self/uid_map`; the daemon's uid is only in the host-side
  `/proc/<pid>/uid_map` of the run (bubblewrap 0.13.0, probed by the acceptance critic on
  2026-11-30). A run started without `--uid` reads the daemon's uid on both sides, which proves
  nothing about the mapping.
- `image.archive` is published where the store opened and a throwaway run held an image
  (`crates/substrate-host/src/probe.rs:180`). The SDK model reads the snapshot as
  `substrate_wire::CapabilityFacts` (`crates/b10x-substrate-sdk/src/model.rs:27`).
- Each fact a rootless OCI run needs gets its SDK accessor from the story that publishes it:
  `image_oci()` (`story:oci-image-received-as-blobs-by-digest`), `writable_top()`
  (`story:oci-run-writes-to-a-private-top-removed-at-its-end`), `workload_supervised()`
  (`story:sdk-drives-workload-routes`), `secret_files()`
  (`story:per-run-secret-value-at-a-file-path`) and `endpoint_peers()`
  (`story:a-port-reached-only-by-the-runs-it-allows`).
- Invariant 4: a client reads verified capability facts and never which driver answered.

## Outcome

The snapshot carries `exec.user-mapping`, published only from the daemon's read of the host-side
`/proc/<pid>/uid_map` and `gid_map` of a throwaway run it started with a `--uid` and `--gid` other
than its own: each holds one line of length 1, mapping the inside id given to the daemon's uid and
gid, set up with no setuid helper and no subordinate range. The SDK `Machine` gains
`user_mapping()` for it, and one predicate, `rootless_oci_workloads()`, true only when each of
`exec.argv-only`, `exec.namespaces`, `exec.cgroup-limits`, `exec.cgroup-kill`, `exec.no-egress`,
`workload.supervised`, `image.oci`, `image.writable-top` and `exec.user-mapping` is published. The
predicate reads the accessors of the stories that publish those facts. `exec.secret-files` and
`endpoint.peers` are not in it: a client reads them with their own accessors, so the predicate
neither waits on nor changes with those stories.

## Scope

- `crates/substrate-host/src/probe.rs`: the throwaway run with a `--uid` and `--gid` other than the
  daemon's, by the spawn path of `story:workload-spec-names-its-user-and-stop`, and the read of its
  host-side maps.
- `crates/substrate-wire/src/lib.rs` and the successor bundle (`xtask/bundle-source/<next>/`,
  `contracts/substrate-wire/<next>/`): the fact and its schema.
- `crates/b10x-substrate-sdk/src/model.rs`: `Machine::user_mapping()` and
  `rootless_oci_workloads()`.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: one case per lane.
- `scripts/delegated-lane.sh`: the new required line. `scripts/gate.sh`: the successor bundle in
  the `check-bundles` list (`:134`).
- The site fact table that `cargo xtask check-docs` derives.

## Domain relations

None: a fact about the daemon and a reading of the snapshot.

## Tests stay fast

The predicate is a unit case on snapshots written as values, in the gate test step. The fact is
read from the probe run the daemon makes once at its start; the clean-room case adds no run and
reads `/v1/machine` once, well under the 60 s per-test bound, and the test step stays within its
120 s budget. On the hosted runner, where `image.writable-top` is absent, the portable case and the
predicate's unit cases are the evidence.

## Acceptance

A client reads from `/v1/machine` and the SDK whether this daemon runs rootless OCI workloads, and
it is true only where each part was proved. Each item is red today: the fact, the accessor and the
predicate do not exist.

1. Delegated lane: `exec.user-mapping` states one uid line and one gid line, each of length 1,
   whose inside id is not the daemon's and whose outside id is the uid (and gid) of the daemon,
   which the test knows because it started the daemon. The runner prints `runtime machine user
   mapping: executed`.
2. Delegated lane: the case starts the daemon with a `PATH` of one directory of the test's own that
   links only `bwrap`, so `docker`, `podman`, `crun` and `newuidmap` are not reachable and no
   subordinate range of `/etc/subuid` can be set up, whatever that file holds. On that
   daemon `exec.user-mapping` is published, and `rootless_oci_workloads()` is true where
   `image.writable-top` was proved, else the case prints `ABSENT (image.writable-top)`.
3. A unit case: a snapshot with all nine facts gives true, and a snapshot lacking any one of them
   gives false, one case per fact (nine cases). A snapshot with all nine and without
   `exec.secret-files` and `endpoint.peers` gives true.
4. Portable lane: the fact is absent, `user_mapping()` is `None`, and the predicate is false.
5. `scripts/delegated-lane.sh` requires the line of item 1, and `bash scripts/gate.sh` exits 0 with
   the successor bundle in its `check-bundles` list.

## Depends on

`story:workload-spec-names-its-user-and-stop` (the `--uid` spawn the probe uses),
`story:oci-run-writes-to-a-private-top-removed-at-its-end` (`writable_top()`, and through it
`image_oci()` of `story:oci-image-received-as-blobs-by-digest`),
`story:sdk-drives-workload-routes` (`workload_supervised()`), and the accepted architecture
decision record, carried by a numbered ADR under `adr/` before code (invariant 8).
