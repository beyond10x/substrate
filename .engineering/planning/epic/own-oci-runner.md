---
format: aep.planning-md/3
id: epic:own-oci-runner
kind: epic
status: draft
title: Substrate runs OCI containers with an OCI runner of its own, no crun, runc or Docker
relations:
- informed_by: epic:oci-image-runs-rootless-on-the-host-driver
- informed_by: architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver
revision: 1
---
## Goal

Substrate runs OCI containers with an OCI runner of its own: no `crun`, no `runc`, no Docker or
podman daemon.

Ordered 2026-11-30 by the owner, verbatim: "file for substrate: we want to create our own impl of
OCI runner". Filed as a draft; nothing is built.

## Found

- `epic:oci-image-runs-rootless-on-the-host-driver` (draft) and its decision
  `architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver` (accepted
  2026-11-30, D7 = A) already run an OCI image by digest with substrate's own code: the daemon
  receives the blobs, applies the layers into a tree, takes the image config as the defaults of
  the workload, and starts it under the host driver's bubblewrap with one mapped id, a private
  tmpfs top and the isolation floor of `AGENTS.md`. No `crun`, `runc` or Docker is used.
- That path still execs bubblewrap for the namespaces, the mounts and the user mapping, and it
  serves only what weft's service parts need.
- The `oci` adapter (`crates/substrate-host/src/confinement/oci.rs`) runs images through Docker or
  podman, in-process, off the wire (ADR 0044 decision 8).

## Beyond the D7 epic

What an own OCI runner adds over the D7 path, each an outcome to decide when this is decomposed:
1. A launcher of substrate's own for the namespaces, mounts, user mapping, seccomp program and
   cgroup placement, in place of the bubblewrap exec, holding the same isolation floor.
2. Runtime-spec coverage: an OCI runtime bundle (`config.json`) as input, with the members a
   caller may name (mounts, devices, capabilities, rlimits, hooks), each served or refused by name.
3. Image sources beyond blobs by digest: a registry pull by digest, an image index with the
   platform chosen by substrate.
4. Storage of layers shared between images (the D7 path keeps one flattened tree per image).
5. A conformance check of the runner against the OCI runtime specification's own tests, where
   they apply to a rootless runner.

## Order

Draft only. It follows `epic:oci-image-runs-rootless-on-the-host-driver`, which serves weft's
first gap; this epic decides which of the outcomes above replace or extend that path. A numbered
ADR under `adr/` precedes any code (invariant 8).
