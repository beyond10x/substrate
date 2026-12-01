---
format: aep.planning-md/3
id: story:workload-spec-names-its-user-and-stop
kind: story
status: active
title: A workload spec names the id its run is mapped to and the signal and grace that stop it
summary: Optional user {uid, gid} as the one mapped id and stop {signal, grace_ms} bounded by MAX_WORKLOAD_STOP_GRACE_MS (300,000), on any image, tar included.
owner: substrate
relations:
- decomposes: epic:oci-image-runs-rootless-on-the-host-driver
- depends_on: story:host-driver-supervised-workload
- depends_on: story:a-workload-restarts-by-policy-and-ends-with-its-lease
scope:
- confidence: cited
  path: crates/substrate-daemon/tests/runtime_vectors.rs
- confidence: cited
  path: crates/substrate-wire/src/lib.rs
- confidence: cited
  path: scripts/delegated-lane.sh
- confidence: cited
  path: scripts/gate.sh
revision: 10
transitions:
- {from: "draft", to: "proposed", at: "2026-12-01T03:33:28Z", actor: "human:operator", revision: 7}
- {from: "proposed", to: "active", at: "2026-12-01T03:33:28Z", actor: "human:operator", revision: 8, decided_on: {"recorded":{"approval":1}}}
---
# Story: a workload spec names the id its run is mapped to and the signal and grace that stop it

## Where the requirement comes from

Item 2 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
story `container-runtime-adapter`, outcome items 1 to 3): a supervised process runs as the user
the caller or the image names, and stops with a grace period. The stop rule of weft names a grace,
90 s when it names none (`weft` `product/cloud/crates/weft-platform/src/node.rs:387-405`). The
stakeholder is the session that maintains `weft`. Decided by
[ADR 0059](../../../adr/0059-the-daemon-unpacks-an-oci-image-by-digest-and-runs-it-rootless-under-the-host-drivers-confinement.md)
(accepted, D7 = A), decision 5 (`user: {uid, gid}` on the spec, one mapped id) and the stop
signal and grace bounded by a wire constant, and by ADR 0056 decision 5 (a stop is the signal,
the grace, then `cgroup.kill`). Neither member is specific to an OCI image: both apply to a
workload on a tar image, so this story needs no OCI story. `story:oci-workload-takes-the-image-config`
fills them from an image config.

## Found

- A workload stop waits `WORKLOAD_STOP_GRACE_MS`, equal to `PROCESS_STOP_GRACE_MS` (10,000)
  (`crates/substrate-wire/src/lib.rs:3142`, `:3155`); no spec member names it.
- **A workload stop signals the bubblewrap leader too.** `HostRun::terminate` sends `SIGTERM` to
  every member of the run's cgroup (`crates/substrate-host/src/workload/run.rs:395`,
  `signal_all(Term, None)`); the exec path leaves the leader out
  (`crates/substrate-host/src/process.rs:2780`, `signal_all(signal, leader)`). A signalled leader
  dies and `--die-with-parent` ends the program with it, so the program's own handler does not
  run (bubblewrap with `--unshare-user --unshare-pid --die-with-parent`, probed by the acceptance
  critic on 2026-12-01). Every workload stop goes through this: the stop route, the stop half of
  the restart route, a lease expiry (`crates/substrate-daemon/src/app/workloads.rs:1074`, `:1747`,
  both through `driver.workload_stop`) and the stop of a run a start overtook
  (`crates/substrate-host/src/workload/mod.rs:486`).
- The run maps one id, that of the daemon (`--unshare-user --disable-userns`,
  `crates/substrate-host/src/process.rs:77`); no `--uid` or `--gid` is passed.
- Under `--disable-userns` a run started with `--uid N` reads `N N 1` in its own
  `/proc/self/uid_map`; the daemon's uid appears only in the host-side `/proc/<pid>/uid_map` of the
  program's pid (bubblewrap 0.13.0, probed by the acceptance critic on 2026-11-30). Corrected
  2026-12-01 by the implementation: that probe ran without `--dev`. A workload's command passes
  `--dev /dev` (`crates/substrate-host/src/process.rs:3727`, the exec's confinement), and with it
  bubblewrap nests a second user namespace in which the first maps uid 0, so the run reads
  `N 0 1` (probed with bubblewrap 0.13.0: `4321 4321 1` without `--dev`, `4321 0 1` with it). The
  host-side read of § 1 item 2 stays the check that the run maps one id to the daemon's; the
  confinement is unchanged.
- `IMAGE_PROGRAM` (`test-support/image_archive.rs`) has `say`, `cat` and `sleep`. A program that
  ends removes its cgroup with its run (`crates/substrate-host/src/workload/mod.rs:535-540`), so a
  host-side read needs a program that stays alive.

## Outcome

A workload spec may name `user: {uid, gid}`, each an integer from 0 to 2,147,483,647 (bubblewrap 0.13.0 refuses a larger `--uid` or `--gid`; ADR 0059 decision 5, corrected 2026-12-01). The run is
then started with bubblewrap `--uid` and `--gid`: it sees that one uid and gid, each mapped to the
daemon's, in one line of length 1. Without `user` the run keeps the daemon's own id, as today.

A spec may name `stop: {signal?, grace_ms?}`. The signal is one of `SIGTERM`, `SIGINT`, `SIGQUIT`,
`SIGHUP`, `SIGUSR1` and `SIGUSR2`, default `SIGTERM`. The grace runs from 0 to
`MAX_WORKLOAD_STOP_GRACE_MS` (300,000), default `WORKLOAD_STOP_GRACE_MS`. **Every** stop of the
workload (the stop route, the restart route's stop, a lease expiry, the stop of a run a start
overtook) delivers the signal to every member of the run's cgroup except the bubblewrap leader,
waits the grace for the cgroup to empty, then `cgroup.kill`s it.

The applied record states the user and the stop it applied. A value out of its range is
`request.schema-invalid` (422), step 1 of ADR 0056 decision 10. The members ship in bundle
`0.35.0`, predecessor `0.34.0`, `adds_routes: 0`.

## Scope

- `crates/substrate-host/src/workload/` (`mod.rs`, `run.rs`, `tests.rs`): the spawn passes `--uid`
  and `--gid`; `terminate` takes the signal and leaves the leader out; `stop_run` takes the grace.
- `crates/substrate-wire/src/lib.rs`, `crates/substrate-wire/src/workload_types.rs`,
  `crates/substrate-wire/src/workload_tests.rs`: optional `user` and `stop` on the deploy input
  and the applied record, `MAX_WORKLOAD_STOP_GRACE_MS`.
- `crates/substrate-daemon/src/app/workloads.rs` and `src/app/tests/workloads.rs`: every
  `driver.workload_stop` passes the spec's stop.
- Bundle `0.35.0`: `xtask/bundle-source/0.35.0/`, `contracts/substrate-wire/0.35.0/`,
  `xtask/src/bundle.rs`, `xtask/src/bundle/workloads.rs` (the checker reads each new member).
  Every read of `contracts/substrate-wire/0.34.0/` that stands for the current bundle moves to
  `0.35.0`, as the `0.34.0` change moved them: the SDK's `include_str!` reads,
  `crates/substrate-wire/src/lib.rs:7441`, `crates/substrate-wire/src/workload_tests.rs:253`,
  `crates/b10x-substrate-conformance/src/registry.rs:17`,
  `crates/substrate-daemon/tests/runtime_vectors.rs:3132`.
- `crates/b10x-substrate-sdk/src/workloads.rs` and `model.rs`: `user` and `stop` on the builder
  and the applied record, so the SDK builds the new deploy input.
- `test-support/image_archive.rs`: `IMAGE_PROGRAM` gains `ids` (prints its `/proc/self/status`
  `Uid:` and `Gid:` lines and its `/proc/self/uid_map` to stdout, then sleeps until signalled),
  `trap <signal>` (prints `got <signal>` on that signal and exits 0) and `ignore <signal>` (sleeps
  with that signal ignored).
- `crates/substrate-daemon/tests/runtime_vectors.rs`: new cases in
  `runtime_clean_room_supervises_workloads` (`WORKLOAD_DELEGATED_NAMES`), shape cases on the
  portable lane; `DELEGATED_CASES` and `PORTABLE_CASES` move by the counts added.
- `scripts/delegated-lane.sh`: the new required lines. `scripts/gate.sh`: `0.35.0` in the
  `check-bundles` list. `AGENTS.md`, `STATUS.md`, `CHANGELOG.md`, `docs/design/01-contract.md`.
- Not here: the `exec.user-mapping` fact of ADR 0059 decision 9, which
  `story:machine-proves-a-rootless-oci-run` publishes. Design 38's table assigns `0.35.0` to
  `secret_values`; its bundle numbers predate the cuts of `0.32.0` to `0.34.0`, and the per-run
  secret story takes the next free number when it is cut.

## Domain relations

No ess/1 document of this repository declares a workload or its user.

- Workload -> mapped id, one-to-one per run: the spec's `user`, else the daemon's id. ADR 0059
  decision 5.
- Workload -> stop rule, one-to-one: the spec's `stop`, else `SIGTERM` and
  `WORKLOAD_STOP_GRACE_MS`.

## Tests stay fast

The bounds are wire and shape cases and unit cases, each well under 1 s, in the gate test step.
The real runs are cases of `runtime_clean_room_supervises_workloads` on its tar image and daemon.
The grace case uses 200 ms, the signal cases a grace of 2,000 ms that the program ends well within.
The function asserts its own elapsed time under 60 s (the delegated lane runs `cargo test`); each
case is timed before it is added, and the test step stays within its 120 s budget.

## Acceptance

A workload on a tar image runs as the id its spec names and stops by the signal and grace its spec
names, on every kind of stop.

**Red on main, for every item but those marked regression guard:** bundle `0.34.0` has no `user`
or `stop` on the deploy input (`deny_unknown_fields`, closed schema
`xtask/bundle-source/0.34.0/documents/schemas/inputs/workloads-deploy.json`), so a spec naming
either is `request.schema-invalid`; `IMAGE_PROGRAM` has no `ids`, `trap` or `ignore`; a stop
signals the leader.

### 1. User

1. Delegated: a workload of `ids` with `user: {uid: 4321, gid: 4321}` holds in its log ring the
   lines `Uid:` and `Gid:` with 4321 as every field, and one `uid_map` line `4321 0 1` (§ Found). Runner
   line `runtime workloads user seen inside: executed`.
2. Delegated: for the same running workload, the test finds in `cgroup.procs` of its
   `applied.cgroup` the pid whose `/proc/<pid>/comm` is `probe` (the program, not the bubblewrap
   leader) and reads its host-side `/proc/<pid>/uid_map` as one line `4321 <daemon uid> 1`. Runner
   line `runtime workloads user maps one id: executed`.
3. Delegated: the `GET /v1/workloads/{id}` record of that workload reads `applied.user`
   `{uid: 4321, gid: 4321}`. Runner line `runtime workloads user applied: executed`.
4. Delegated: a workload of `say` deployed without `user` and `stop` reads `applied.user` equal to
   the test process's own `getuid()` and `getgid()` and `applied.stop`
   `{signal: "SIGTERM", grace_ms: 10000}`. Runner line `runtime workloads defaults applied: executed`.

### 2. Stop

1. Delegated: a workload of `trap SIGINT` with `stop: {signal: "SIGINT", grace_ms: 2000}`, once
   stopped, holds `got SIGINT` in its log ring. Runner line `runtime workloads stop signal: executed`.
2. Delegated: that workload ends `stopped` with `last_exit.cause: stop` and `last_exit.code` 0.
   Runner line `runtime workloads stop signal ends the program: executed`.
3. Delegated: before its stop, that workload's record reads `applied.stop`
   `{signal: "SIGINT", grace_ms: 2000}`. Runner line `runtime workloads stop applied: executed`.
4. Delegated: a workload of `ignore SIGTERM` with `stop: {grace_ms: 200}` is stopped; the stop
   call, from request to answer, takes at least 200 ms and under 5 s, and answers `stopped` with
   `last_exit.cause: stop`. Runner line `runtime workloads stop grace: executed`.
5. Delegated: after that, its cgroup, read through `applied.cgroup`, does not exist on the host.
   Runner line `runtime workloads stop grace leaves no cgroup: executed`.
6. Delegated: a workload of `trap SIGINT` with `stop: {signal: "SIGINT", grace_ms: 2000}`,
   restarted through the restart route, holds `got SIGINT` in its log ring. Runner line `runtime
   workloads restart stops by the spec: executed`.
7. Host unit `a_stop_signals_every_member_but_the_leader`: on a fake cgroup with a leader and two
   members, the stop signals the two members and not the leader.
8. Daemon unit `a_lease_expiry_stops_by_the_spec`: with a fake driver, the stop of a lease expiry
   carries the spec's signal and grace.
9. Host unit `an_overtaken_run_stops_by_the_spec`: the stop of a run a start overtook carries the
   spec's signal and grace.

### 3. The wire

1. Wire unit `a_deploy_takes_grace_300000_and_refuses_300001`: the `0.35.0` deploy schema accepts
   `stop.grace_ms` 300,000 and refuses 300,001 as `request.schema-invalid`.
2. Wire unit `a_deploy_takes_uid_2147483647_and_refuses_2147483648`: the same for `user.uid` (and
   `user.gid`).
3. Wire unit `a_deploy_takes_sigusr2_and_refuses_sigkill`: the same for `stop.signal`.
4. Portable lane: the three refusals of items 1 to 3 answer 422 `request.schema-invalid`, each
   compared with its `0.35.0` HTTP vector.
5. Regression guard, green on main and outside the red-on-main claim: wire unit
   `a_deploy_without_user_or_stop_hashes_as_on_0_34_0` compares the request hash of one fixed deploy
   without `user` and `stop` with a hex literal computed on main before this change's first edit;
   the commit that adds it names that main commit.

### 4. The bundle and the lane

1. `cargo xtask check-bundles 0.35.0` exits 0; its `bundle.json` names `0.34.0` as predecessor and
   `adds_routes: 0`. On main it fails: no such source or bundle.
2. Checker case `a_stop_grace_bound_other_than_the_wire_constant_is_reported` in
   `xtask/src/bundle/workloads.rs`: a `0.35.0` deploy schema whose `stop.grace_ms` maximum is not
   `MAX_WORKLOAD_STOP_GRACE_MS` is reported.
3. Checker case `a_stop_signal_enum_off_its_six_is_reported`: a deploy schema whose `stop.signal`
   enum differs from the six signals above is reported.
4. `scripts/gate.sh` lists `0.35.0` in its `check-bundles` list.
5. `scripts/delegated-lane.sh` requires every runner line of § 1 and § 2.
6. `0.35.0` holds the HTTP vector `vectors/http/workload-deploy-user-and-stop.json`: a deploy with
   `user: {uid: 4321, gid: 4321}` and `stop: {signal: "SIGINT", grace_ms: 2000}` and its accepted
   answer.
7. SDK unit `the_builder_sends_user_and_stop`: a deploy built with that `user` and `stop`
   serializes to the request body of that vector.

## Depends on

`story:host-driver-supervised-workload` and `story:a-workload-restarts-by-policy-and-ends-with-its-lease`
(the restart route and the lease expiry whose stops § 2 covers), ADR 0059 accepted.
