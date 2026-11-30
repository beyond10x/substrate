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
- depends_on: story:oci-workload-takes-the-image-config
- depends_on: story:oci-run-writes-to-a-private-top-removed-at-its-end
- informed_by: story:confinement-adapter-on-the-wire
revision: 1
---
# Story: the machine states the single-id user mapping, and the SDK reads every fact of a rootless OCI run

## Where the requirement comes from

Item 4 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
story `container-runtime-adapter`, acceptance 3): the node reports `IsolationLevel::Container`
only when the daemon proves it. Today weft derives it from `exec.argv-only`, `exec.namespaces`,
`exec.cgroup-limits`, `exec.cgroup-kill` and `exec.no-egress`
(`weft` `product/cloud/crates/weft-platform/src/local/substrate.rs:411-437`). The stakeholder is
the session that maintains `weft`. Decided by
`architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver`, decisions 1,
5 and 9.

## Found

- `NamespaceFacts` states which namespaces a run gets, and nothing states the user mapping
  (`crates/substrate-wire/src/lib.rs:5202-5209`). The probe publishes them
  (`crates/substrate-host/src/probe.rs:210`). That the mapped uid is the daemon's is inferred
  in design 38 § 16 (I9) and not proved.
- `image.archive` is published where the store opened and a throwaway run held an image
  (`crates/substrate-host/src/probe.rs:180`). The SDK model reads the snapshot as
  `substrate_wire::CapabilityFacts` (`crates/b10x-substrate-sdk/src/model.rs:27`).
- Invariant 4: a client reads verified capability facts and never which driver answered.

## Outcome

The snapshot carries `exec.user-mapping`, published only from the `uid_map` and `gid_map` a
throwaway run read. Each holds one line of length 1, mapping the inside id to the daemon's
uid and gid, set up with no setuid helper and no subordinate range. The SDK `Machine` exposes it
beside `image.oci`, `image.writable-top`, `workload.supervised`, `exec.secret-files` and
`endpoint.peers`. It also exposes one predicate over them, `rootless_oci_workloads()`, true only
when every fact a rootless OCI workload needs is published. A clean-room case reads the whole set
on each lane.

## Scope

- `crates/substrate-host/src/probe.rs`: the throwaway run reads its own maps.
- `crates/substrate-wire/src/lib.rs` and the successor bundle: the fact and its schema.
- `crates/b10x-substrate-sdk/src/model.rs`: the fields and the predicate.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: one case per lane.
- The site fact table that `cargo xtask check-docs` derives.

## Domain relations

None: a fact about the daemon and a reading of the snapshot.

## Tests stay fast

The predicate is a unit case on snapshots written as values, in the gate test step. The fact is
read from the probe run the daemon makes once at its start; the clean-room case adds no run. On
the hosted runner, where `image.writable-top` is absent, the portable case is the evidence that
the predicate is false.

## Acceptance

A client reads from `/v1/machine` and the SDK whether this daemon runs rootless OCI workloads, and
it is true only where each part was proved:

1. Delegated lane: `exec.user-mapping` states one uid and one gid line of length 1, whose outside
   id is the uid of the daemon. `rootless_oci_workloads()` is true when the daemon ran with
   `docker` and `podman` absent from its `PATH` and no `/etc/subuid` entry for its user.
2. Portable lane: the fact is absent and the predicate is false.
3. A unit case: a snapshot with every fact but `image.writable-top` gives false, and so does one
   with every fact but `exec.no-egress`.
4. `bash scripts/gate.sh` exits 0.

## Depends on

`story:oci-workload-takes-the-image-config`,
`story:oci-run-writes-to-a-private-top-removed-at-its-end` and the acceptance of the architecture
decision record. `exec.secret-files` and `endpoint.peers` join the predicate as their stories land;
until then the predicate names them as not yet required.
