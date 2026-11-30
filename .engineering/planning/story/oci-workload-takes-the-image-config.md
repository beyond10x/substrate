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
- depends_on: story:oci-run-writes-to-a-private-top-removed-at-its-end
- depends_on: story:workload-spec-names-its-user-and-stop
scope:
- confidence: cited
  path: crates/b10x-substrate-sdk/src/lib.rs
- confidence: cited
  path: crates/b10x-substrate-sdk/src/model.rs
- confidence: cited
  path: crates/b10x-substrate-sdk/tests/managed.rs
- confidence: cited
  path: crates/substrate-daemon/tests/runtime_vectors.rs
- confidence: cited
  path: crates/substrate-host/src/image
- confidence: cited
  path: crates/substrate-wire/src/lib.rs
- confidence: cited
  path: scripts/delegated-lane.sh
- confidence: cited
  path: scripts/gate.sh
revision: 3
---
# Story: a workload on an OCI image runs the command, environment, working directory and user of the image unless its spec names them

## Where the requirement comes from

Item 2 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
story `container-runtime-adapter`, outcome items 1 to 3): a long-lived supervised process runs
from the image with the argv, environment and working directory of the image or of the caller,
and stops with the image's stop signal. The stakeholder is the session that maintains `weft`.
Decided by `architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver`
(accepted, D7 = A), decisions 5 and 6, Q2 A (the environment merged by name, the spec winning) and
Q3 A (a named user refused unless the spec names a numeric one).

## Found

- The `argv` of a workload is required, "the archive carries no default command", and `cwd`
  defaults to `/`
  (`adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md:66-70`).
- The spec members `user` and `stop` are `story:workload-spec-names-its-user-and-stop`'s; this
  story fills them from the image config when the spec names none.
- A workload on an OCI image is refused without `image.writable-top`
  (`story:oci-run-writes-to-a-private-top-removed-at-its-end`), so every run of this story needs
  that story first.
- Nothing reads a config `User`; the run maps the daemon's id
  (`crates/substrate-host/src/process.rs:77`).

## Outcome

A workload deployed on an OCI image (`story:oci-image-received-as-blobs-by-digest`) runs the
config `Entrypoint` followed by `Cmd` when its spec names no `argv`. It takes `WorkingDir` when the
spec names no `cwd`, and the config `Env` merged by name under the spec `env`. When the spec names
no `user`, it runs as the numeric config `User` (`uid` or `uid:gid`), or 0 when the config names
none, as the one id the run maps to the daemon's. When the spec's `stop` names no signal, it is
stopped with the config `StopSignal`, else `SIGTERM`. The applied record states each of `argv`,
`cwd`, `env`, `user` and the stop signal, and whether it came from the config or the spec. On a
tar image nothing changes: `argv` stays required.

## Scope

- `crates/substrate-host/src/image/`: the config read (the parse is the OCI story's), and a pure
  function resolving a spec against a config.
- The workload module of the host crate (`story:host-driver-supervised-workload`): the spawn takes
  the resolved `argv`, `cwd`, `env` and the `user` and `stop` of
  `story:workload-spec-names-its-user-and-stop`.
- `crates/substrate-wire/src/lib.rs`, the successor bundle (`xtask/bundle-source/<next>/`,
  `contracts/substrate-wire/<next>/`): `argv` optional on the workload spec for an OCI image, the
  source of each member on the applied record, refusals `workload.argv-absent` and
  `image.user-unresolved` with vectors.
- `crates/b10x-substrate-sdk/src/lib.rs`, `model.rs`: the workload builder of
  `story:sdk-drives-workload-routes` takes an absent `argv`, and the `user` and `stop` members; the
  applied record's sources.
- `crates/b10x-substrate-sdk/tests/managed.rs`: one delegated SDK case.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: the workload function, on an in-memory OCI
  image whose config names the program; `IMAGE_PROGRAM` (`:9633-9655`) gains `env` (prints its
  environment), `pwd`, `id` (prints `/proc/self/status` `Uid:` and `Gid:`) and uses the `trap
  <signal>` of `story:workload-spec-names-its-user-and-stop`.
- `scripts/delegated-lane.sh`: the new runtime line (`:869-875` list) and SDK line (`:776-778`).
  `scripts/gate.sh`: the successor bundle in the `check-bundles` list (`:134`).

## Domain relations

No ess/1 document of this repository declares a workload or an image config.

- Workload -> image, many-to-one; the image is held while a run of the workload exists, and a
  delete of a held image is `image.in-use`. Inferable (inferred from `ImageHold`,
  `crates/substrate-host/src/image/store.rs:109-131`, and `start_exec_on_image`,
  `crates/substrate-host/src/lib.rs:1032`; no ess/1 document declares it).
- Workload spec -> image config, each member taken whole from the spec when named, else from the
  config; the environment merged by name. Stated by the requester ("the image's or the
  caller's argv, environment and working directory"); the merge is Q2 A of the accepted
  architecture decision record.

## Tests stay fast

The resolution of a spec against a config is a pure function with unit cases, each well under
1 s, in the gate test step. The real runs are two cases in the workload function of the delegated
lane of `runtime_vectors.rs`, on an in-memory OCI image, and one SDK case in `tests/managed.rs`.
The stop case uses a grace of 2,000 ms that the trapping program ends well within. Each function
starts its daemon once and stays under the 60 s per-test bound; each case is timed before it is
added, and the test step stays within its 120 s budget.

## Acceptance

A workload on an OCI image runs what the image config says unless its spec says otherwise, as the
id it names, and stops by the signal it names. Each item is red today: a workload on an OCI image
without `argv` is `request.schema-invalid`, and nothing reads a config.

1. Delegated lane: an image whose config has `Entrypoint` `["/prog"]`, `Cmd` `["serve"]`,
   `WorkingDir` `/srv`, `Env` `["A=1","B=2"]`, `User` `"4321"` and `StopSignal` `SIGINT`. A spec
   with `env` `B=3` and nothing else runs `/prog serve` in `/srv` with `A=1` and `B=3`.
   `/proc/self/status` shows uid 4321 and `/proc/self/uid_map` one line `4321 4321 1`; the host's
   `/proc/<pid>/uid_map` of a pid in the run's `applied.cgroup` reads `4321 <daemon uid> 1`. A stop
   puts `got SIGINT` in the log ring. The runner prints `runtime workloads oci config: executed`.
2. The same image with a spec `argv`, `cwd` and `user: {uid: 0, gid: 0}` runs those, and the
   host's `/proc/<pid>/uid_map` reads `0 <daemon uid> 1`. The applied record names `spec` as the
   source of `argv`, `cwd` and `user` and `config` as the source of `env` and the stop signal.
3. A config `User` `"nginx"` and a spec without `user` is `image.user-unresolved`. A config with no
   `Entrypoint` or `Cmd` and a spec without `argv` is `workload.argv-absent`. Both are refused
   before dispatch and compared with their vectors. A workload on a tar image without `argv` is
   still `request.schema-invalid`.
4. SDK, delegated lane: a test deploys on the OCI image of item 1 through the builder with `stop:
   {grace_ms: 2000}` and no `argv`, and reads the applied record: `argv` `["/prog","serve"]` from
   `config`, and the stop grace from `spec`. It prints `sdk oci workload config delegated:
   executed`.
5. `scripts/delegated-lane.sh` requires the lines of items 1 and 4, and `bash scripts/gate.sh`
   exits 0 with the successor bundle in its `check-bundles` list.

## Depends on

`story:oci-image-received-as-blobs-by-digest` (the config parse),
`story:oci-run-writes-to-a-private-top-removed-at-its-end` (a workload on an OCI image is refused
without its fact), `story:workload-spec-names-its-user-and-stop` (the members this story fills),
`story:host-driver-supervised-workload`, `story:sdk-drives-workload-routes` (the builder), and the
accepted architecture decision record, carried by a numbered ADR under `adr/` before code
(invariant 8).
