---
format: aep.planning-md/3
id: epic:oci-image-runs-rootless-on-the-host-driver
kind: epic
status: draft
title: An OCI image by digest runs rootless as a supervised workload on the host driver
summary: 'Epic container-runtime of weft: OCI blobs by digest, a rootless workload with a private top, secret files, peer-only ports and proving facts; no container daemon (D5 = A).'
owner: substrate
relations:
- informed_by: epic:long-lived-service-on-the-host-driver
- informed_by: epic:container-driver-entry
revision: 1
---
# Epic: an OCI image by digest runs rootless as a supervised workload on the host driver

## Where the requirement comes from

The epic `container-runtime` of the `weft` repository (its stories `container-runtime-adapter`,
`node-image-records` and `ports-node-images-local`): weft runs `service` parts under isolation
`Container`, from an OCI image by digest, with their contract ports, links and secrets. weft
reaches Substrate only over the wire, through `b10x-substrate-sdk` (decision A6 of weft: all
confinement is in `substrate-daemon`). The stakeholder is the session that maintains `weft`.

The operator decided D5 = A on 2026-11-30: Substrate unpacks an OCI image by digest and runs it
rootless under its own confinement. No root step, no `/etc/subuid` entry, no Docker or podman
daemon, a single-id user mapping.

## Found

- An image is a gzip tar named by the sha256 of its bytes, and only that
  (`adr/0055-the-daemon-unpacks-a-root-filesystem-from-a-sha256-named-archive.md:47`). ADR 0055
  decision 9 keeps OCI images unserved on the host driver (`:184`). Design 38 lists them as the
  second input, out of its scope (`docs/design/38-long-lived-service-on-the-host-driver.md:900`).
- The view of an image run binds the top-level entries of the tree read-only, with nothing
  writable over them (`crates/substrate-host/src/image/view.rs:3-8`).
- The `argv` of a workload is required, and "the archive carries no default command"
  (`adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md:68`).
- A per-run secret value reaches the run as a sealed memfd at a descriptor, "no file the run can
  see by path" (`adr/0058-a-start-carries-a-per-run-secret-value-held-in-memory.md:132`).
- An inbound endpoint listens on the host, so any process of the host can reach it
  (`adr/0057-an-inbound-endpoint-is-a-daemon-relay-into-a-no-egress-run.md:71`, `:109`).
- The capability snapshot does not state the user mapping (`NamespaceFacts`,
  `crates/substrate-wire/src/lib.rs:5202-5209`), and the SDK has no image call
  (`crates/b10x-substrate-sdk/src/lib.rs:1593` sets `image: None` on every start).
- The `oci` adapter runs an image through Docker or podman, in-process, and is not on the wire
  (`crates/substrate-host/src/confinement/oci.rs:1-2`; ADR 0044 decision 8).

## Outcome

On the host driver, with no container daemon and no privilege, a caller can, over the wire and
through the Rust SDK:

1. hand Substrate an OCI image as blobs by digest. Substrate verifies every digest, unpacks the
   layers into a root filesystem it owns, and answers present, absent or digest-mismatch;
2. run a supervised workload from it: its own user, mount, pid, ipc, uts and network namespaces
   with a single-id mapping; cgroup v2 limits; the command, environment, working directory and
   user of the image or of the caller; a private writable top over read-only layers, removed when
   the run ends; secret files; a stop with a grace period; the state events of ADR 0056;
3. make a declared port reachable by the runs it allows, at an address Substrate reports, and by
   nothing else;
4. read from the machine facts that all of this is proved, so weft reports
   `IsolationLevel::Container` only when the daemon proves it.

## Stories

| item | story |
|---|---|
| 1 | `story:oci-image-received-as-blobs-by-digest` |
| 2 | `story:oci-workload-takes-the-image-config`, `story:oci-run-writes-to-a-private-top-removed-at-its-end`, `story:per-run-secret-value-at-a-file-path`, `story:sdk-drives-workload-routes` |
| 3 | `story:a-port-reached-only-by-the-runs-it-allows` |
| 4 | `story:machine-proves-a-rootless-oci-run` |

Already planned, and not repeated here: the workload family
(`story:host-driver-supervised-workload`, ADR 0056), the tar image store
(`story:root-filesystem-from-a-digest-named-archive`, ADR 0055, bundle `0.31.0`), the inbound
endpoint (`story:inbound-endpoint-for-a-confined-exec`, ADR 0057) and the per-run secret value
(`story:a-start-delivers-a-per-run-secret-value`, ADR 0058).

## Decisions

- `architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver` records
  D5 = A. It reverses ADR 0055 decision 9 and amends ADR 0055 decisions 1 and 7, ADR 0056
  decision 2 and the delivery rule of ADR 0058. It changes neither ADR 0044 decision 8 nor the
  Docker driver track. A numbered ADR under `adr/` carries it before code (invariant 8).
- `architecture-decision-record:a-declared-port-is-reachable-only-from-the-runs-it-allows`: a new
  reach between two confined runs, beside the exposures of ADR 0057.
  `decision-blocker:who-picks-the-address-a-peer-dials` holds its open question.

## Order

1. `story:oci-image-received-as-blobs-by-digest`, after the tar store.
2. `story:sdk-drives-workload-routes`, after `story:host-driver-supervised-workload`.
3. `story:oci-workload-takes-the-image-config` and
   `story:oci-run-writes-to-a-private-top-removed-at-its-end`, side by side, after 1 and the
   workload family.
4. `story:per-run-secret-value-at-a-file-path` after the private top and the per-run secret
   value; `story:machine-proves-a-rootless-oci-run` after 3.
5. `story:a-port-reached-only-by-the-runs-it-allows` after the inbound endpoint, the workload
   family and its blocker, beside 3 and 4.

## Out of scope

Registries, pull, build and push; an image index (the caller selects the platform); `crun` or any
second runtime; the `oci` adapter on the wire; the Docker driver of plan 03; a workload that
survives its daemon (ADR 0056, not decided); the address names of cloudspec, which the caller maps
onto the peer list.
