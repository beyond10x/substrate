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
revision: 1
---
# Story: a start puts a per-run secret value at a read-only file path in the view of the run

## Where the requirement comes from

Item 2 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
epic `container-runtime`, outcome 4: "a secret with every key is delivered at start"): an image
built elsewhere reads its secrets from files, so the run gets the files the caller hands in. The
stakeholder is the session that maintains `weft`. Decided by
`architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver`, decision 8,
which amends ADR 0058 for this one member.

## Found

- `secret_values: [{slot, fd, value}]` reaches the run as a sealed memfd at a descriptor, named
  by `SUBSTRATE_SECRET_SLOTS`, and "no file the run can see by path"
  (`adr/0058-a-start-carries-a-per-run-secret-value-held-in-memory.md:132`). An unmodified image
  does not read a descriptor.
- A workload value lives in memory for the life of the workload, and a policy restart gets the
  same value (`adr/0058-a-start-carries-a-per-run-secret-value-held-in-memory.md:90`).
- The driver already puts bytes from a descriptor at a view path with `--perms 0555
  --ro-bind-data` (`crates/substrate-host/src/process.rs:9917`).

## Outcome

An entry of `secret_values` on a workload spec, an exec start or a session start may name an
absolute `path`. The run then finds the value at that path, as a read-only file of mode `0400`
owned by the id it runs as, put there from the sealed memfd by `--ro-bind-data`. The value is in
no file of the host, no argument, no environment variable, no record, event, log or error. A
parent directory the tree lacks is made on the private top. On a view without one, it is
`image.mount-target-absent`, as today. The fact `exec.secret-files` is published only where a
throwaway run read a value at its path. Without it, a start naming `path` is refused by name.

## Scope

- `crates/substrate-host/src/secrets.rs`, `memfd.rs`, `process.rs`: the bind at the path.
- `crates/substrate-wire/src/lib.rs` and the successor bundle: the optional `path`, the fact, the
  refusals `exec.secret-files-unserved` (501) and `exec.secret-file-path-invalid` (422, relative,
  `..`, beneath `/proc`, `/dev` or a fixed mount, or two entries at one path), each with a vector.
- `crates/b10x-substrate-sdk/src/`: the builders take `path`.
- `crates/substrate-daemon/tests/runtime_vectors.rs`.

## Domain relations

No ess/1 document of this repository declares a secret value or a run.

- Run -> secret file, one-to-many, at most `MAX_SECRET_SLOTS` (8) shared with slots; the value is
  held in memory for the life of the workload and is put again at each run. Decided in accepted
  ADR 0058, decisions 2 and 6 (no ess/1 document, no code yet).

## Tests stay fast

The path rules are unit cases in the gate test step. The real run is one case in the workload
function of the delegated lane. Like the proof of ADR 0058, it searches every byte the daemon
wrote and answered during the run, and every file under its state directory, for the value. The
case is timed before it is added.

## Acceptance

A value handed in at a start is readable at its path inside the run and nowhere on the host:

1. Delegated lane: a workload on an OCI image with `secret_values` `[{slot: "db", fd: 5, value:
   "s3cr3t-value", path: "/run/secrets/db"}]` reads `s3cr3t-value` from `/run/secrets/db`, finds
   the file mode `0400` and a write to it refused. `/run/secrets` does not exist in the image.
2. After a restart by policy the next run reads the same value at the path. After the run ends,
   the byte search finds the value in no response, record, event, log, ledger file or file of the
   host.
3. A relative path, a path with `..`, a path beneath `/proc`, and two entries at one path are each
   `exec.secret-file-path-invalid` before dispatch, compared with their vectors.
4. Portable lane: `exec.secret-files` is absent, and a start naming `path` is
   `exec.secret-files-unserved`.
5. `bash scripts/gate.sh` exits 0.

## Depends on

`story:a-start-delivers-a-per-run-secret-value`,
`story:oci-run-writes-to-a-private-top-removed-at-its-end`, and the acceptance of the
architecture decision record.
