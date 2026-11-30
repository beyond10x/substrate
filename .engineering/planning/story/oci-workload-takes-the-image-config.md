---
format: aep.planning-md/3
id: story:oci-workload-takes-the-image-config
kind: story
status: draft
title: A workload on an OCI image runs the command, environment, working directory and user of the image unless its spec names them
summary: Entrypoint and Cmd, WorkingDir, Env merged by name, numeric User as the one mapped id, StopSignal and a named stop grace.
owner: substrate
relations:
- decomposes: epic:oci-image-runs-rootless-on-the-host-driver
- depends_on: story:oci-image-received-as-blobs-by-digest
- depends_on: story:host-driver-supervised-workload
- depends_on: story:sdk-drives-workload-routes
revision: 1
---
# Story: a workload on an OCI image runs the command, environment, working directory and user of the image unless its spec names them

## Where the requirement comes from

Item 2 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
story `container-runtime-adapter`, outcome items 1 to 3): a long-lived supervised process runs
from the image with the argv, environment and working directory of the image or of the caller,
and stops with a grace period. The stop rule of weft names a grace, 90 s when it names none
(`weft` `product/cloud/crates/weft-platform/src/node.rs:387-405`). The stakeholder is the session
that maintains `weft`. Decided by
`architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver`, decisions 5
and 6.

## Found

- The `argv` of a workload is required, "the archive carries no default command", and `cwd`
  defaults to `/`
  (`adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md:66-70`).
- A stop waits "the grace interval", which no spec member names (`:120`). A host process waits a
  fixed `PROCESS_STOP_GRACE_MS` of 10,000 (`crates/substrate-wire/src/lib.rs:3100`).
- The run maps one id, that of the daemon (`--unshare-user --disable-userns`,
  `crates/substrate-host/src/process.rs:77`). Nothing reads a `User` of an image; ADR 0056 names
  the mapped uid an inferred point (I9).

## Outcome

A workload deployed on an OCI image (`story:oci-image-received-as-blobs-by-digest`) runs the
config `Entrypoint` and `Cmd` when its spec names no `argv`. It takes `WorkingDir` when the spec
names no `cwd`, and the config `Env` merged by name under the spec `env`. It runs as the numeric
config `User`, or 0, as the one id the run maps to the daemon, unless the spec names `user`. It is
stopped with the config `StopSignal`, or `SIGTERM`, and a grace the spec may name within a wire
bound. The applied record states each value and whether it came from the config or the spec. A
spec `stop` member applies to a workload on a tar image too.

## Scope

- `crates/substrate-host/src/image/`: the config read (the parse is the OCI story).
- The workload module of the host crate (`story:host-driver-supervised-workload`): the spawn
  takes the resolved `argv`, `cwd`, `env`, `--uid` and `--gid`, and the stop takes signal and
  grace.
- `crates/substrate-wire/src/lib.rs`, the successor bundle: optional `argv`, `user` and `stop` on
  the workload spec, `MAX_WORKLOAD_STOP_GRACE_MS`, refusals `workload.argv-absent` and
  `image.user-unresolved` with vectors.
- `crates/b10x-substrate-sdk/src/`: the workload builder of `story:sdk-drives-workload-routes`
  takes the optional members.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: the workload lane function.

## Domain relations

No ess/1 document of this repository declares a workload or an image config.

- Workload -> image, many-to-one; the image is held while a run of the workload exists, and a
  delete of a held image is `image.in-use`. Inferable (inferred from `ImageHold`,
  `crates/substrate-host/src/image/store.rs:109-131`, and `start_exec_on_image`,
  `crates/substrate-host/src/lib.rs:1032`; no ess/1 document declares it).
- Workload spec -> image config, each member taken whole from the spec when named, else from the
  config; the environment merged by name. Stated by the requester ("the image's or the
  caller's argv, environment and working directory"); the merge of the environment is Q2 of the
  architecture decision record, default A.

## Tests stay fast

The resolution of the spec against a config is a pure function with unit cases, each well under
1 s, in the gate test step. The real run is one case in the workload function of the delegated
lane of `runtime_vectors.rs`, on the in-memory OCI image of the OCI story, with the static program
started once. A stop with a grace of 200 ms keeps it short; the case is timed before it is added.

## Acceptance

A workload on an OCI image runs what the image config says unless its spec says otherwise, as the
id it names, and stops by the signal and grace it names:

1. Delegated lane: an image whose config has `Entrypoint` `["/prog"]`, `Cmd` `["serve"]`,
   `WorkingDir` `/srv`, `Env` `["A=1","B=2"]`, `User` `"1000"` and `StopSignal` `SIGINT`. A spec
   with `env` `B=3` and nothing else runs `/prog serve` in `/srv` with `A=1` and `B=3`.
   `/proc/self/status` shows uid 1000, and `/proc/self/uid_map` holds one line, `1000 <daemon uid>
   1`. A stop delivers `SIGINT`.
2. The same image with a spec `argv`, `cwd` and `user {uid: 0, gid: 0}` runs those. The applied
   record names the source of each member.
3. A spec with `stop: {grace_ms: 200}` on a program that ignores the signal ends `stopped` with
   `last_exit.cause: stop`, killed after the grace, and no process of its cgroup remains. A grace
   over the bound is `request.schema-invalid`.
4. A config `User` `"nginx"` and a spec without `user` is `image.user-unresolved`. A config with no
   `Entrypoint` or `Cmd` and a spec without `argv` is `workload.argv-absent`. Both are refused
   before dispatch and compared with their vectors.
5. `bash scripts/gate.sh` exits 0.

## Depends on

`story:oci-image-received-as-blobs-by-digest`, `story:host-driver-supervised-workload`,
`story:sdk-drives-workload-routes`, and the acceptance of the architecture decision record.
