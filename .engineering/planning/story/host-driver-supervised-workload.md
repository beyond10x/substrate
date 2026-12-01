---
format: aep.planning-md/3
id: story:host-driver-supervised-workload
kind: story
status: implemented
title: A confined workload on the host driver is deployed, runs until stopped and is reconciled after a daemon restart
summary: 'Consumer gap 1: the workload family of design 01 section 3.3 on the host driver, confined like an exec, supervised by the daemon, no container daemon.'
owner: substrate
relations:
- decomposes: epic:long-lived-service-on-the-host-driver
- depends_on: story:root-filesystem-from-a-digest-named-archive
scope:
- confidence: cited
  path: AGENTS.md
- confidence: cited
  path: STATUS.md
- confidence: inferred
  path: contracts/substrate-wire/0.33.0
- confidence: cited
  path: crates/substrate-daemon/src/app/health.rs
- confidence: cited
  path: crates/substrate-daemon/src/app/routes.rs
- confidence: inferred
  path: crates/substrate-daemon/src/app/tests/workloads.rs
- confidence: inferred
  path: crates/substrate-daemon/src/app/workloads.rs
- confidence: cited
  path: crates/substrate-daemon/tests/runtime_vectors.rs
- confidence: cited
  path: crates/substrate-host/src/lib.rs
- confidence: inferred
  path: crates/substrate-host/src/workload
- confidence: cited
  path: crates/substrate-store/src/schema.rs
- confidence: cited
  path: crates/substrate-wire/src/lib.rs
- confidence: inferred
  path: crates/substrate-wire/src/workload_tests.rs
- confidence: cited
  path: docs/design/01-contract.md
- confidence: cited
  path: scripts/delegated-lane.sh
- confidence: cited
  path: scripts/gate.sh
- confidence: cited
  path: test-support/image_archive.rs
- confidence: inferred
  path: xtask/bundle-source/0.33.0
- confidence: cited
  path: xtask/src/bundle.rs
- confidence: inferred
  path: xtask/src/bundle/workloads.rs
revision: 10
transitions:
- {from: "draft", to: "proposed", at: "2026-11-30T20:06:35Z", actor: "human:operator", revision: 8}
- {from: "proposed", to: "active", at: "2026-11-30T20:06:36Z", actor: "human:operator", revision: 9, decided_on: {"recorded":{"approval":1}}}
- {from: "active", to: "implemented", at: "2026-11-30T23:02:20Z", actor: "human:operator", revision: 10, decided_on: {"recorded":{"test_result":1,"approval":1}}}
---
# Story: a confined workload on the host driver runs until stopped and is relaunched after a daemon restart

## Where the requirement comes from

Consumer gap 1 of the `weft` repository (`cloudspec` `docs/platform-ports.md` § 10, commit
`2ed72c2`): "A long-lived, supervised process from a root filesystem, on the host driver (N3).
First need: every instance that does not end within an exec's bounds: any Service replica, and
ess-system workloads." The stakeholder is the maintainer of `weft`. The weft test
`ports-node-workloads-local` reads the same outcomes from its side; no item below depends on it.

## Decided by

- [ADR 0056](../../../adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md)
  (accepted 2026-11-28, D1 = A, `approval-record:operator-answers-design-38-questions-2026-11-28`):
  decision 1 (the family and the fact `workload.supervised`), 2 (the spec), 3 (the routes),
  4 (status), 5 (the state machine), 6 (confinement), 7 (ledger operations), 8 (reconcile after a
  daemon restart), 9 (events and logs), 10 (refusals and their order).
- [ADR 0059](../../../adr/0059-the-daemon-unpacks-an-oci-image-by-digest-and-runs-it-rootless-under-the-host-drivers-confinement.md)
  decision 6 moves the defaults of `argv`, `cwd`, `env`, user and stop signal from an OCI image
  config to `story:oci-workload-takes-the-image-config`; decision 5's `user` and decision 6's stop
  members are `story:workload-spec-names-its-user-and-stop`'s; decision 10 makes each slice its own
  successor bundle. This story names none of those members.
- [ADR 0060](../../../adr/0060-a-declared-port-of-a-run-is-reachable-only-from-the-runs-its-endpoint-allows.md)
  decisions 3 and 7: `dials` belongs to `story:a-port-reached-only-by-the-runs-it-allows`.
- ADR 0056 decision 2 excludes `secret_slots` and `secret_values` from the first slice;
  `story:a-start-delivers-a-per-run-secret-value` owns them (ADR 0058). This story carries neither.

**ADR 0056 needs one amendment sentence** (the caller makes it; this story does not edit the ADR),
after decision 2: "The first slice is cut as two successor bundles: the first holds `restart` with
`never` alone and serves no `lease_ttl`, restart route, lease renewal, `backoff` state or events
`workload.backoff` and `workload.lease-expired`; the next widens `restart` to `on-failure` and
`always` and adds the rest (`story:a-workload-restarts-by-policy-and-ends-with-its-lease`)."

## The two slices

| | this story (bundle `0.33.0`) | `story:a-workload-restarts-by-policy-and-ends-with-its-lease` (the next bundle) |
|---|---|---|
| spec | `name`, `image: {digest}`, `argv`, `cwd?`, `env`, `restart` (enum `never` only), `limits`, `labels`, `aperture` / `apertures` | `restart` widened to `on-failure` and `always`; optional `lease_ttl` |
| routes | deploy, get, list, stop, start, delete, logs (7) | restart, lease renewal (2) |
| observed states | `starting`, `running`, `stopping`, `stopped`, `exited`, `failed` (only from a refused relaunch, decision 8) | `backoff`; `failed` after `MAX_WORKLOAD_CONSECUTIVE_RESTARTS` |
| `last_exit.cause` | `exit`, `signal`, `limit`, `stop`, `daemon-restart`, `start-failed` | `lease-expired` |
| events | `workload.deployed`, `.running`, `.exited`, `.failed`, `.stopping`, `.stopped`, `.deleted` | `workload.backoff`, `workload.lease-expired` |
| constants | `WORKLOAD_STOP_GRACE_MS` (10,000), `WORKLOAD_BACKOFF_BASE_MS` (1,000), `WORKLOAD_BACKOFF_MAX_MS` (60,000), `MAX_WORKLOAD_LOG_BYTES`, `MAX_WORKLOADS_PER_SUBJECT` (32), `MAX_WORKLOADS_PER_DEPLOYMENT` (128) | `WORKLOAD_STABLE_MS` (30,000), `MAX_WORKLOAD_CONSECUTIVE_RESTARTS` (100) |

Two points where this story takes more than "restart never" alone, each because ADR 0056
decision 8 needs it here:

- `failed` and `workload.failed` are in this slice: a relaunch whose predicate no longer holds ends
  `failed`, `cause: start-failed`. Ending it any other way here would change meaning when the next
  bundle lands, which is not additive.
- The back-off function `min(WORKLOAD_BACKOFF_BASE_MS x 2^k, WORKLOAD_BACKOFF_MAX_MS)` is here,
  because a cgroup removal that fails at reconcile is retried with it. The `backoff` state, the
  reset after `WORKLOAD_STABLE_MS` and the bound of consecutive restarts are the next story's.

## The `restart` member: carried, with `never` alone

The member is required, as ADR 0056 decision 2 has it, and its enum in `0.33.0` is `["never"]`.
The next story widens the enum to `["never", "on-failure", "always"]`. Reason:

- Invariant 6 makes a successor additive: it rewrites no released byte, and the checker pins its
  routes and paths (`check_compatibility`, `xtask/src/bundle.rs:324`). Widening a request enum is
  the precedent: `0.29.0` added a word to `sandbox.requires.facts`.
  `story:contract-gate-predecessor-adjacency` (implemented) makes the next bundle name `0.33.0`
  as its predecessor, so the widening is checked against this bundle and not against `0.32.0`.
- With the member required now, every deploy this bundle accepts is still valid with the same
  bytes under the next one, so it serializes and hashes the same and a replay of it answers the
  same operation.
- Leaving the member out would force the next bundle to add it as optional, and it could never
  become required: that change would refuse every request without it. An absent `restart` and
  `restart: never` would then be two spellings of one spec, with two request hashes.
- A deploy here naming `on-failure` or `always` is `request.schema-invalid` (422), so a client
  learns by name that the policy is not served. The next bundle turns that request valid.

## What changes

1. Wire, bundle `0.33.0` (predecessor `0.32.0`): the seven routes above under the hosted `exec`
   scope, the fact `workload.supervised`, the spec, status and applied record of ADR 0056
   decisions 2 and 4 within this slice, the `workload-id` definition (`^wl_[A-Za-z0-9]+$`, at most
   32 characters), the event variants above with `resource_kind: workload` and the observation
   `workload-transition`, the constants above, and the refusals `workload.unserved` (501),
   `workload.limit` (429), `workload.cpu-over-ceiling` (422), `workload.name-taken` (409),
   `workload.not-found` (404) and `workload.not-stopped` (409), each a wire constant with a
   vector. `cargo xtask check-bundle 0.33.0` (`xtask/src/bundle/workloads.rs`) holds each to its
   constant and row.
2. Host driver: a `workload` module beside `host_process`, reached through the `Driver` trait
   only (invariant 4). A run is built by the exec's `command` with the image view of ADR 0055, in
   its own cgroup named from the workload id and the run counter, with `pids.max`, `memory.max`,
   `memory.swap.max` 0 and `cpu.max` from `cpu_millicores` (decision 6). Stop: signal the cgroup
   with `SIGTERM`, wait `WORKLOAD_STOP_GRACE_MS`, `cgroup.kill`, observe emptiness, `stopped`.
   `WORKLOAD_STOP_GRACE_MS` is 10,000, the value of `PROCESS_STOP_GRACE_MS`;
   `story:workload-spec-names-its-user-and-stop` makes it the default of its optional `stop`
   member and does not define it again. One log ring per workload (decision 9).
3. Daemon: the routes, keyed and durable before dispatch (ADR 0005), the refusal order of
   decision 10 steps 1 to 6 and 8, the reconcile pass of decision 8 before the workload routes
   answer, and the events.
4. Store: a `workloads` table holding the spec, `env` included (W22), the desired state and the
   run counter, and an `image_holds` row per workload, removed by delete.
5. Prose: invariant 6 and the lane counts in `AGENTS.md`, `STATUS.md`, and design 01 § 3.3 and
   § 8, edited with the bundle.

## Scope

- `crates/substrate-wire/src/lib.rs` and a new `crates/substrate-wire/src/workload_tests.rs`.
- `crates/substrate-host/src/lib.rs` (the `Driver` trait) and a new
  `crates/substrate-host/src/workload/` with `tests.rs`.
- `crates/substrate-daemon/src/app/routes.rs`, a new `crates/substrate-daemon/src/app/workloads.rs`
  and `crates/substrate-daemon/src/app/tests/workloads.rs`, `crates/substrate-daemon/src/app/health.rs`
  (the refusal-code count).
- `crates/substrate-store/src/schema.rs`.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: the function
  `runtime_clean_room_supervises_workloads` and its `WORKLOAD_DELEGATED_NAMES`, and a
  `Daemon::kill` beside `Daemon::close` that sends `SIGKILL`.
- `test-support/image_archive.rs`: `IMAGE_PROGRAM` gains `say <text>` (writes `<text> out` to
  stdout and `<text> err` to stderr, then sleeps until signalled), `connect <ip> <port>`,
  `userns` and `env`, as the host crate's image-view probe has them.
- `xtask/bundle-source/0.33.0/`, `contracts/substrate-wire/0.33.0/`, `xtask/src/bundle.rs`, a new
  `xtask/src/bundle/workloads.rs`.
- `scripts/delegated-lane.sh`, `scripts/gate.sh`, `AGENTS.md`, `STATUS.md`,
  `docs/design/01-contract.md`.

## Tests stay fast

The state machine, the stop grace, the back-off of a failed removal and the ring bounds are unit
cases on a test clock and on in-memory rings, each well under 1 s, in the gate test step. The
refusals are unit cases of the daemon on a stub driver. The portable cases start one daemon
without the fact. The real runs are one function of the delegated lane,
`runtime_clean_room_supervises_workloads`, on a tar image of `IMAGE_PROGRAM` built once in that
function. It starts one daemon, plus one more on the same state for the daemon-restart cases. Every
poll reads `GET /v1/workloads/{id}` every 100 ms up to the deadline its item names, and a missed
deadline fails the case. The longest deadline is 10 s, and no stop waits out the 10,000 ms grace,
because `say` ends on `SIGTERM`. No case makes a network request.

Who enforces the 60 s bound differs by lane:

- **Gate test step.** The function's portable branch runs under cargo-nextest, which kills a test
  at 60 s (`.config/nextest.toml:5`: `slow-timeout` period 30 s, `terminate-after = 2`). The step
  keeps its 120 s budget.
- **Delegated lane.** The lane runs `cargo test` (`scripts/delegated-lane.sh:849`), which kills
  nothing. So the function asserts its own elapsed time under 60 s (§ 16 item 3). Killing a test
  at 60 s on that lane is `story:delegated-lane-kills-a-test-at-60-s`. This story does not depend
  on it, because the assertion decides its own bound.

A time over 5 s is named in the change.

## Acceptance

A caller deploys a confined workload from an image by digest, reads it running, reads its log,
stops, starts and deletes it, and finds it relaunched after a daemon restart.

**Red on main, for every item:** `contracts/substrate-wire/0.32.0/operations.json` has no
`/v1/workloads` route, so a workload request answers as an unknown route. No fact
`workload.supervised`, no workload constant or refusal, no `workloads` table, no `workload`
module of the host crate and no `0.33.0` bundle exists. Each named test, function and runner line
below is absent, so the lane and the gate do not print or run it. One item is outside this
claim: § 15 item 9 is a regression guard, green on main, and is marked as one.

Terms:

- *The function* is `runtime_clean_room_supervises_workloads` in
  `crates/substrate-daemon/tests/runtime_vectors.rs`. Its daemon has `--image-store` and one
  `--local-endpoint`. Its image is a tar archive holding `IMAGE_PROGRAM` at `/bin/probe` and
  `IMAGE_OS_RELEASE` at `/etc/os-release`, built as the images function builds its archive
  (`runtime_vectors.rs:10091-10096`) and uploaded through `/v1/images`. That is why item 8.1's
  `probe cat /etc/os-release` exits 0.
- *Runner line:* each delegated case prints `runtime workloads <case>: executed`, and its
  `<case>` is an entry of `WORKLOAD_DELEGATED_NAMES`. `scripts/delegated-lane.sh` lists each line
  in its `runtime_vectors` loop (after `:884`), so the lane exits 1 when one is not printed.
- *The cgroup of a run* is `<cgroup root>/<applied.cgroup>`, with `applied.cgroup` read from
  `GET /v1/workloads/{id}` and the path read on the host.
- *Compared with its row:* the answer's status and code equal the `substrate_wire` refusal row,
  and `cargo xtask check-bundles 0.33.0` holds the bundle's vector to the same row.
- *Unit files:* `crates/substrate-host/src/workload/tests.rs` (host),
  `crates/substrate-daemon/src/app/tests/workloads.rs` (daemon),
  `crates/substrate-wire/src/workload_tests.rs` (wire), all in the gate test step.

The spec of the delegated cases is `{name, image: {digest}, argv, env: {GREETING: "hi"}, restart:
"never", limits: {processes: 16, memory_bytes: 67108864, cpu_millicores: 500}, labels: {}}`
unless an item says otherwise.

### 1. The fact

1. Delegated: `GET /v1/machine` lists `workload.supervised: true`. Runner line `runtime
   workloads fact: executed`.
2. Host unit `a_failed_image_view_probe_publishes_no_workload_fact`: a driver whose throwaway
   image-view run fails publishes no `workload.supervised` (decision 1, invariant 3).

### 2. The portable lane

In `check_workloads_unserved` of the function, counted in its portable cases and in
`PORTABLE_CASES`:

1. `GET /v1/machine` lists no `workload.supervised`.
2. A well-formed deploy answers 501 `workload.unserved`, compared with its row.
3. The ledger row of that deploy (`GET /v1/ops/{operation}`) has `state: refused`.
4. A deploy whose `limits` holds `timeout_ms` answers 422 `request.schema-invalid`, not 501: the
   shape is step 1 and the fact step 2 of decision 10.
5. A deploy with `restart: "on-failure"` answers 422 `request.schema-invalid`.
6. A deploy with a `lease_ttl` member answers 422 `request.schema-invalid`.

### 3. Deploy and run

1. Delegated: a deploy of `say hello` answers an id matching `^wl_` and `desired: running`. A poll
   reads `observed.state: running` within 5 s. Runner line `runtime workloads deploy runs:
   executed`.
2. Delegated: the applied record of that workload names the image digest. Runner line `runtime
   workloads applied image: executed`.
3. Delegated: the applied record names run counter 1. Runner line `runtime workloads applied run
   counter: executed`.
4. Delegated: `GET /v1/events` holds `workload.deployed` before `workload.running` for that id,
   each with `resource_kind: workload` and the deploy as its cause. Runner line `runtime
   workloads deploy events: executed`.
5. Delegated: a second deploy with the same operation id and body answers the same workload id.
   Runner line `runtime workloads deploy replayed: executed`.
6. Delegated: after that replay, `GET /v1/workloads` lists that name once. Runner line `runtime
   workloads deploy replayed lists one: executed`.

### 4. Confinement

Delegated, each read on the host or from the log of a run of `/bin/probe`:

1. While `say` runs, the cgroup of its run reads `pids.max` 16. Runner line `runtime workloads
   cgroup pids: executed`.
2. `memory.max` reads 67108864. Runner line `runtime workloads cgroup memory: executed`.
3. `memory.swap.max` reads 0. Runner line `runtime workloads cgroup swap: executed`.
4. `cpu.max` reads `50000 100000`. Runner line `runtime workloads cgroup cpu: executed`.
5. `probe connect 192.0.2.1 80` logs `rc=-1 errno=<ENETUNREACH>`. Runner line `runtime workloads
   no egress: executed`.
6. `probe userns` logs `rc=-1`. Runner line `runtime workloads no nested user namespace:
   executed`.
7. `probe env` logs exactly `GREETING=hi` and `PWD=/`. Runner line `runtime workloads cleared
   environment: executed`.
8. Host unit `a_workload_run_carries_every_floor_flag_of_the_exec_command`: the bubblewrap argv of
   a workload run holds `--unshare-user`, `--disable-userns`, `--unshare-ipc`, `--unshare-pid`,
   `--unshare-net`, `--unshare-uts`, `--new-session`, `--die-with-parent`, `--clearenv` and the
   seccomp program of an exec built by the same `command` (decision 6).

### 5. Apertures

The forwarder of a workload that names a local endpoint connects to `<directory>/<workload id>`,
because a workload carries no `local_endpoint_key` (design 38 § 6.2). The id is known only after
the deploy answers, so the test serves the listener after the deploy and before a second run.
Before that, no socket exists, and the forwarder accepts and then closes the connection.

1. Delegated: a `restart: never` workload whose `aperture` names the daemon's local endpoint runs
   `probe connect 127.0.0.1 <port>`. Its first run ends `exited` within 5 s while no listener is
   served. The test then serves a Unix listener at `<directory>/<workload id>` and starts the
   workload. Within 5 s of that start, the listener has accepted exactly one connection. Runner
   line `runtime workloads aperture reaches its endpoint: executed`.
2. Delegated: the log of that second run holds `rc=0`. Runner line `runtime workloads aperture
   connect succeeds: executed`.
3. Delegated: the same program in a workload naming no aperture logs `rc=-1`. Runner line
   `runtime workloads no aperture connects nowhere: executed`.
4. Delegated: after the workload of item 3 ends `exited`, the listener of item 1 has still
   accepted exactly one connection. Runner line `runtime workloads no aperture reaches no
   endpoint: executed`.
5. Delegated: a deploy naming an aperture the daemon does not declare answers the code an exec
   start naming it answers, compared with its row. Runner line `runtime workloads undeclared
   aperture refused: executed`.
6. Delegated: the ledger row of that deploy has `state: refused`. Runner line `runtime workloads
   undeclared aperture recorded: executed`.

### 6. Stop

1. Delegated: a stop of the running `say` workload is followed by a poll that reads
   `observed.state: stopped` within 5 s. Runner line `runtime workloads stop: executed`.
2. Delegated: after that stop, `last_exit.cause` is `stop`. Runner line `runtime workloads stop
   cause: executed`.
3. Delegated: after that stop, the cgroup of its run does not exist on the host. Runner line
   `runtime workloads stop leaves no cgroup: executed`.
4. Delegated: `GET /v1/events` holds `workload.stopping` before `workload.stopped` for it. Runner
   line `runtime workloads stop events: executed`.
5. Delegated: a second stop answers the record unchanged and adds no event. Runner line `runtime
   workloads stop when stopped: executed`.
6. Host unit `a_stop_kills_the_cgroup_only_after_workload_stop_grace_ms`, on a test clock with a
   cgroup that stays occupied: `SIGTERM` at t0, `cgroup.kill` at t0 + 10,000 ms and not before,
   then emptiness observed before `stopped`.
7. Wire unit `the_workload_stop_grace_is_the_host_process_grace`: `WORKLOAD_STOP_GRACE_MS` is
   10,000 and equals `PROCESS_STOP_GRACE_MS`.

### 7. Start

1. Delegated: a start of the stopped workload is followed by a poll that reads `running` within
   5 s. Runner line `runtime workloads start after stop: executed`.
2. Delegated: after that start, `restarts` is 1. Runner line `runtime workloads start counts:
   executed`.
3. Delegated: after that start, the applied record names run counter 2. Runner line `runtime
   workloads start new run: executed`.
4. Delegated: a start of a running workload answers the record unchanged. Runner line `runtime
   workloads start when running: executed`.

### 8. An end under `never`

1. Delegated: a workload of `probe cat /etc/os-release` reads `exited` within 5 s, with
   `last_exit.code` 0 and `cause: exit`. Runner line `runtime workloads never exits: executed`.
2. Delegated: 3 s after that, it is still `exited` with `restarts` 0. Runner line `runtime
   workloads never restarts nothing: executed`.
3. Delegated: a workload of `probe cat /absent` (exit status 3) reads `exited` with
   `last_exit.code` 3 within 5 s. Runner line `runtime workloads never exits nonzero: executed`.
4. Delegated: `GET /v1/events` holds `workload.exited` for the workload of item 1. Runner line
   `runtime workloads exit event: executed`.

### 9. Logs

1. Delegated: `GET /v1/workloads/{id}/logs` of the `say hello` workload holds `hello out`.
   Runner line `runtime workloads logs stdout: executed`.
2. Delegated: the same read holds `hello err`. Runner line `runtime workloads logs stderr:
   executed`.
3. Delegated: after the stop of § 6 and the start of § 7, the read holds two `hello out` lines,
   one per run. Runner line `runtime workloads logs survive a run: executed`.
4. Host unit `the_workload_ring_keeps_its_last_max_workload_log_bytes`: after 9 MiB written, the
   ring holds the last 8 MiB.
5. Host unit `a_workload_log_line_is_cut_at_16_kib`.
6. Daemon unit `a_workload_log_read_answers_at_most_1_mib`.
7. Daemon unit `no_workload_event_carries_env_or_a_log_byte`: the serialized events of a deploy,
   a stop and a delete hold neither the value of `env` nor a byte the program wrote.

### 10. Get and list

1. Delegated: `GET /v1/workloads` lists every workload the function deployed, each id once. Runner
   line `runtime workloads list: executed`.
2. Delegated: `GET /v1/workloads/wl_absent` answers 404 `workload.not-found`, compared with its
   row. Runner line `runtime workloads get absent: executed`.
3. Daemon unit `another_subjects_workload_is_not_found`: get, stop, start, delete and logs of a
   workload of another subject each answer 404 `workload.not-found`.

### 11. Delete

1. Delegated: a delete of a running workload answers 409 `workload.not-stopped`, compared with its
   row. Runner line `runtime workloads delete while running: executed`.
2. Delegated: after that refusal, the workload still reads `running`. Runner line `runtime
   workloads delete refused leaves it running: executed`.
3. Delegated: a delete of the stopped workload answers 200. Runner line `runtime workloads
   delete: executed`.
4. Delegated: after that delete, a get of it answers `workload.not-found`. Runner line `runtime
   workloads delete removes the record: executed`.
5. Delegated: after that delete, its logs read answers `workload.not-found`. Runner line `runtime
   workloads delete ends the ring: executed`.
6. Delegated: `GET /v1/events` holds `workload.deleted` for it. Runner line `runtime workloads
   delete event: executed`.
7. Daemon unit `deleting_a_workload_removes_its_image_hold`: after the delete, the store holds no
   `image_holds` row of the workload.

### 12. Deploy refusals

Each before dispatch, compared with its row, with its ledger row at `state: refused`:

1. Delegated: a second deploy of a name in use, under a new operation id, answers 409
   `workload.name-taken`. Runner line `runtime workloads name taken: executed`.
2. Daemon unit `the_33rd_workload_of_a_subject_is_a_workload_limit`: 429 `workload.limit`.
3. Daemon unit `the_129th_workload_of_a_deployment_is_a_workload_limit`: 429 `workload.limit`.
4. Daemon unit `cpu_above_the_exec_cpu_cores_ceiling_is_refused`: 422
   `workload.cpu-over-ceiling`.
5. Daemon unit `a_deploy_on_an_absent_image_is_image_not_found`: 404 `image.not-found`.
6. Daemon unit `the_deploy_refusals_answer_in_decision_10_order`: for each pair of adjacent steps
   from 3 to 6, a deploy earning both answers the earlier step.
7. Daemon `health.rs` unit `the_refusal_codes_are_the_wire_constants` counts the six workload
   codes above.

### 13. After a daemon restart (ADR 0056 decision 8)

Delegated: the function deploys `say again` and reads the cgroup of its run (C1). It also deploys
and stops a second workload. It sends `SIGKILL` to the daemon (`Daemon::kill`), so C1 is left on
the host, then starts a second daemon on the same state, store and cgroup root.

1. A poll reads the first workload `running` within 10 s of the second daemon answering its
   socket. Runner line `runtime workloads relaunched after a daemon restart: executed`.
2. C1 does not exist on the host. Runner line `runtime workloads relaunch removed the old cgroup:
   executed`.
3. The applied record names run counter 2. Runner line `runtime workloads relaunch new run:
   executed`.
4. The cgroup of that run is not C1. Runner line `runtime workloads relaunch new cgroup: executed`.
5. `restarts` is 1. Runner line `runtime workloads relaunch counts: executed`.
6. `last_exit.cause` is `daemon-restart`. Runner line `runtime workloads relaunch cause:
   executed`.
7. Exactly one directory under the cgroup root carries the workload id: one run, no duplicate.
   Runner line `runtime workloads relaunch one cgroup: executed`.
8. The `cgroup.procs` of that directory is not empty. Runner line `runtime workloads relaunch
   runs: executed`.
9. The `workload.running` event of the relaunch names the deploy as its cause (decision 7). Runner
   line `runtime workloads relaunch event cause: executed`.
10. The stopped workload is still `stopped`. Runner line `runtime workloads restart leaves a
    stopped workload: executed`.
11. Its `restarts` is unchanged. Runner line `runtime workloads restart counts no stopped
    workload: executed`.
12. No cgroup of it exists on the host. Runner line `runtime workloads restart leaves no cgroup
    of a stopped workload: executed`.
13. Daemon unit `reconcile_removes_the_old_cgroup_before_the_relaunch`: in the calls a stub driver
    records, the removal of the leftover cgroup comes before the spawn.
14. Daemon unit `reconcile_runs_before_the_workload_routes_answer`: the first get after `App::new`
    returns answers `starting` with run counter 2.
15. Daemon unit `reconcile_sets_observed_null_and_clears_probed_at_first`.
16. Host unit `a_relaunch_never_spawns_while_a_cgroup_of_the_workload_exists`: with a cgroup whose
    removal fails, no spawn happens.
17. Host unit `a_relaunch_keeps_observed_null_while_removal_fails`.
18. Host unit `a_failed_removal_is_retried_after_workload_backoff_base_ms`, on the test clock.
19. Daemon unit `a_deploy_durable_but_never_dispatched_is_started_by_reconcile`.
20. Daemon unit `a_relaunch_without_its_image_fact_ends_failed`: a snapshot without
    `image.archive` at the restart ends the workload `failed` with `last_exit.cause:
    start-failed`.
21. Daemon unit `a_refused_relaunch_names_its_code_in_the_failed_event`: that `workload.failed`
    event carries `image.archive-unserved`.

### 14. Store

1. Store unit `a_workload_env_is_kept_in_the_workloads_table`: the row of a deployed workload holds
   its `env`.
2. Daemon unit `a_workload_env_is_not_in_the_ledger`: the ledger row of the deploy holds no value
   of `env`.

### 15. Bundle `0.33.0`

1. `cargo xtask check-bundles 0.33.0` exits 0. On main it fails: no `0.33.0` source or bundle.
2. `contracts/substrate-wire/0.33.0/bundle.json` names `0.32.0` as its predecessor.
3. That `bundle.json` states `adds_routes: 7`.
4. `xtask/src/bundle/workloads.rs` holds `WORKLOAD_STOP_GRACE_MS`, `WORKLOAD_BACKOFF_BASE_MS`,
   `WORKLOAD_BACKOFF_MAX_MS`, `MAX_WORKLOAD_LOG_BYTES`, `MAX_WORKLOADS_PER_SUBJECT` and
   `MAX_WORKLOADS_PER_DEPLOYMENT` each to its wire constant.
5. The same checker holds the vector of each of the six workload refusals to its row.
6. The same checker reads the `restart` enum of the deploy schema as exactly `["never"]`.
7. The same checker finds no `lease_ttl` property in the deploy schema.
8. `scripts/gate.sh` ends its `check-bundles` list (`:132-135`) with `0.32.0 0.33.0`.
9. Regression guard, green on main and outside the red-on-main claim: `bash scripts/gate.sh` exits
   0 with every released bundle byte for byte unchanged.

### 16. The lane

1. `scripts/delegated-lane.sh` lists every runner line above.
2. `DELEGATED_CASES` and `PORTABLE_CASES` move by the function's counts, which the lane's sum
   assertion (`runtime_vectors.rs:10707`) checks.
3. The function reads an `Instant` at its first line. Before it returns, it asserts that less than
   60 s has passed, so a run past 60 s fails the case on the delegated lane, where `cargo test`
   (`scripts/delegated-lane.sh:849`) kills nothing. It prints `runtime workloads elapsed <ms>`,
   and `scripts/delegated-lane.sh` requires that line. Red on main: the function does not exist.

## Depends on

- `story:root-filesystem-from-a-digest-named-archive`: the image store, the upload and the view.
  It shipped in bundle `0.31.0` (ADR 0055).
- ADRs 0056, 0059 and 0060, accepted (above). Nothing is blocked on a decision; the amendment
  sentence above is the caller's.
