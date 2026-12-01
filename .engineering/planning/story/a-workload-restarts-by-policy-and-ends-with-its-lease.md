---
format: aep.planning-md/3
id: story:a-workload-restarts-by-policy-and-ends-with-its-lease
kind: story
status: implemented
title: A workload restarts by its policy and ends with its lease
summary: 'Consumer gap 1, second half: restart on-failure and always with back-off and failed, the restart route, lease_ttl, lease renewal and lease-expired, in the bundle after the first workload slice.'
owner: substrate
relations:
- decomposes: epic:long-lived-service-on-the-host-driver
- depends_on: story:host-driver-supervised-workload
- depends_on: story:sdk-drives-workload-routes
scope:
- confidence: cited
  path: AGENTS.md
- confidence: cited
  path: STATUS.md
- confidence: cited
  path: crates/b10x-substrate-sdk/src/lib.rs
- confidence: cited
  path: crates/b10x-substrate-sdk/src/model.rs
- confidence: cited
  path: crates/b10x-substrate-sdk/tests/managed.rs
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
  path: xtask/src/bundle.rs
- confidence: inferred
  path: xtask/src/bundle/workloads.rs
revision: 10
transitions:
- {from: "draft", to: "proposed", at: "2026-12-01T00:53:20Z", actor: "human:operator", revision: 7}
- {from: "proposed", to: "active", at: "2026-12-01T00:53:27Z", actor: "human:operator", revision: 8, decided_on: {"recorded":{"approval":1}}}
- {from: "active", to: "implemented", at: "2026-12-01T03:10:41Z", actor: "human:operator", revision: 10, decided_on: {"recorded":{"test_result":1,"approval":1}}}
---
# Story: a workload restarts by its policy and ends with its lease

## Where the requirement comes from

Consumer gap 1 of the `weft` repository (`cloudspec` `docs/platform-ports.md` § 10, commit
`2ed72c2`), second half: a Service replica that ends is started again, and a workload whose owner
went away ends with its lease. The stakeholder is the maintainer of `weft`.
`story:host-driver-supervised-workload` serves the first half (deploy, run, stop, start, delete,
logs, reconcile after a daemon restart) with `restart: never` alone. This story widens it.

## Decided by

[ADR 0056](../../../adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md)
(accepted 2026-11-28, `approval-record:operator-answers-design-38-questions-2026-11-28`):

- decision 2: `restart` is `never`, `on-failure` or `always`; `lease_ttl` is optional,
  `MIN_LEASE_TTL_MS` to `MAX_LEASE_TTL_MS` (1,000 to 86,400,000);
- decision 3: the routes restart (`POST /v1/workloads/{id}/restart`) and lease renewal
  (`POST /v1/workloads/{id}/lease/renew`);
- decision 4: `last_exit.cause` `lease-expired`;
- decision 5: an end under each policy, the back-off `min(1,000 ms x 2^k, 60,000 ms)` with `k`
  reset by a run of `WORKLOAD_STABLE_MS` (30,000 ms), `failed` after
  `MAX_WORKLOAD_CONSECUTIVE_RESTARTS` (100) consecutive ends, a start resetting it, and restart
  as stop then start under one operation;
- decision 7: a lease expiry is a stop the daemon originates under its own actor, recorded
  durably before the driver acts; a restart by policy is not an operation;
- decision 9: the events `workload.backoff` and `workload.lease-expired`.

ADR 0059 decision 10 makes this slice its own successor bundle. The ADR 0056 amendment that
`story:host-driver-supervised-workload` stated has landed: decision 2, "Amended 2026-11-30",
cuts the first slice as two successor bundles, `0.33.0` with `restart: never` alone and the next
with the rest, the decisions unchanged. This story needs no other amendment.

One extension of decision 10: it names `workload.not-found` (404) for a stop, start, restart or
delete of an absent workload or another subject's, and does not name lease renewal. This story
extends that refusal to lease renewal (§ 5 item 8), consistent with stop, start and restart; the
code and its status are the ones decision 10 already names.

A second extension, decided 2026-12-01 after the adversary review of the first implementation:
decisions 2 and 7 do not say what a start or restart of a workload whose lease ended does. A
start or restart of a workload with `lease_ttl` takes a new lease, expiring `lease_ttl` after
that operation; the old lease stops nothing after it. A workload whose lease ended while the
daemon was down is expired by reconcile, not relaunched. The adversary cases
`adversary_a_start_after_the_lease_ended_is_not_undone_by_that_lease`,
`adversary_a_restart_after_the_lease_ended_is_not_undone_by_that_lease` and
`adversary_a_lease_that_ended_while_the_daemon_was_down_is_not_relaunched` decide it.

## What it adds to the first slice

| | added here |
|---|---|
| spec | `restart` enum widened from `["never"]` to `["never", "on-failure", "always"]`; optional `lease_ttl` |
| routes | restart, lease renewal (`adds_routes: 2`) |
| observed states | `backoff`; the path into `failed` after `MAX_WORKLOAD_CONSECUTIVE_RESTARTS` consecutive ends (the state and `workload.failed` exist since the first slice, for a refused relaunch) |
| `last_exit.cause` | `lease-expired` |
| events | `workload.backoff`, `workload.lease-expired` |
| constants | `WORKLOAD_STABLE_MS`, `MAX_WORKLOAD_CONSECUTIVE_RESTARTS`; the back-off function and its two constants exist since the first slice |
| SDK | the restart policies on the builder of `story:sdk-drives-workload-routes`, `lease_ttl` on it, and the calls `restart` and `renew_lease` on its client |

Each change is additive against the first slice's bundle: every deploy it accepts is accepted here
with the same bytes and the same request hash, and an enum only gains values. The restart policy
type of `story:sdk-drives-workload-routes` is `#[non_exhaustive]`, so the new variants break no
caller of the SDK.

## Scope

- `crates/substrate-wire/src/lib.rs`, `crates/substrate-wire/src/workload_tests.rs`.
- `crates/substrate-host/src/workload/` and its `tests.rs`.
- `crates/substrate-daemon/src/app/routes.rs`, `crates/substrate-daemon/src/app/workloads.rs`,
  `crates/substrate-daemon/src/app/tests/workloads.rs`, `crates/substrate-daemon/src/app/health.rs`.
- `crates/substrate-store/src/schema.rs`: the lease of a workload.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: a new function
  `runtime_clean_room_restarts_workloads_by_policy` with its own `WORKLOAD_POLICY_DELEGATED_NAMES`.
- `crates/b10x-substrate-sdk/src/lib.rs`, `model.rs`, `tests/managed.rs`. These files are also
  `story:sdk-drives-workload-routes`'s, which this story depends on, so the two never run at once.
- `xtask/bundle-source/0.34.0/`, `contracts/substrate-wire/0.34.0/`, `xtask/src/bundle.rs`,
  `xtask/src/bundle/workloads.rs`.
- The SDK's unit tests read HTTP vectors of `contracts/substrate-wire/0.33.0/` by
  `include_str!` in `crates/b10x-substrate-sdk/src/lib.rs` (ten reads on main: eight of
  `vectors/http/machine-probe.json`, for example `:2580`, and one each of `exec-get.json` and
  `pipe-session-start.json`), plus any `story:sdk-drives-workload-routes` adds. Each moves to
  `contracts/substrate-wire/0.34.0/` in this change, as the `0.33.0` change moved each from
  `0.32.0`.
- `scripts/delegated-lane.sh`, `scripts/gate.sh`, `AGENTS.md`, `STATUS.md`,
  `docs/design/01-contract.md`.

## Tests stay fast

The back-off sequence, the reset, the bound of 100 consecutive ends and a stop that fails are unit
cases on a test clock, each well under 1 s, in the gate test step. No real run waits out the back-off
past its second step. The real runs are one function of the delegated lane,
`runtime_clean_room_restarts_workloads_by_policy`, on the tar image of `IMAGE_PROGRAM` of the first
slice, against one daemon. Every poll reads `GET /v1/workloads/{id}` every 100 ms up to the
deadline its item names; a missed deadline fails the case. Each deadline covers the back-off it
waits for, `WORKLOAD_BACKOFF_BASE_MS` (1,000 ms) for the first restart and 2,000 ms for the second,
plus at most 3 s, and the longest is 5 s. No case makes a network request.

Who enforces the 60 s bound differs by lane:

- **Gate test step.** The function's portable branch and the wire and daemon units run under
  cargo-nextest, which kills a test at 60 s (`.config/nextest.toml:5`: `slow-timeout` period
  30 s, `terminate-after = 2`). The step keeps its 120 s budget.
- **Delegated lane.** The lane runs `cargo test` (`scripts/delegated-lane.sh:854` for the runtime
  vectors, `require_executed -p b10x-substrate-sdk managed` at `:776` for the SDK), which kills
  nothing. So the policy function and each delegated SDK case assert their own elapsed time under
  60 s (§ 9 item 3). Killing a test at 60 s on that lane is
  `story:delegated-lane-kills-a-test-at-60-s`. This story does not depend on it, because the
  assertions decide their own bound.

A time over 5 s is named in the change.

## Acceptance

A workload under `on-failure` or `always` is started again after the back-off and ends `failed`
after its bound. A restart route stops and starts it. A workload whose lease is not renewed is
stopped with the cause `lease-expired`.

**Red on main, for every item:** main ships the first slice, bundle `0.33.0`, whose
`contracts/substrate-wire/0.33.0/operations.json` serves `workloads.deploy`, `.get`, `.list`,
`.stop`, `.start`, `.delete` and `.logs`. What `0.33.0` lacks is what the items need:

- no restart route and no lease renewal route (neither `/restart` nor `/lease/renew` under
  `/v1/workloads/{workload_id}`);
- no `lease_ttl`: the deploy schema has no such member and refuses unknown members, so a deploy
  with one is `request.schema-invalid`;
- the narrow enum: `workload-restart` in `schemas/common.json` is `["never"]`, so a deploy with
  `on-failure` or `always` is `request.schema-invalid`;
- none of the tests, functions, runner lines or constants named below (`WORKLOAD_STABLE_MS`,
  `MAX_WORKLOAD_CONSECUTIVE_RESTARTS`, `runtime_clean_room_restarts_workloads_by_policy`,
  `WORKLOAD_POLICY_DELEGATED_NAMES`, the `runtime workloads <case>` and `sdk workload ...` lines of
  this story) exists, and the SDK's workload builder and client
  (`story:sdk-drives-workload-routes`) have no `on-failure` or `always` policy, no `lease_ttl`,
  and no `restart` or `renew_lease` call.

Two items are outside this claim, each a regression guard, green on main and marked as one: § 6
item 3 and § 8 item 7.

Terms are those of `story:host-driver-supervised-workload`. *Runner line:* each delegated case
prints `runtime workloads <case>: executed`, and its `<case>` is an entry of
`WORKLOAD_POLICY_DELEGATED_NAMES`. `scripts/delegated-lane.sh` lists each line in its
`runtime_vectors` loop, so the lane exits 1 when one is not printed. *Host*, *daemon* and *wire
unit* name the same test files as there.

### 1. On failure

1. Delegated: an `on-failure` workload of `probe cat /absent`, which exits 3 at once, is followed
   by a poll that reads `restarts` of at least 1 within 4 s. Runner line `runtime workloads
   on-failure restarts: executed`.
2. Delegated: that workload's `last_exit.code` is 3 with `cause: exit`. Runner line `runtime
   workloads on-failure last exit: executed`.
3. Delegated: a poll of `GET /v1/events` reads a second `workload.running` for that workload
   within 4 s of its deploy, with a `workload.backoff` between the first and the second. Runner
   line `runtime workloads backoff event: executed`.
4. Delegated: an `on-failure` workload of `probe sleep 1` reads `exited` within 5 s. Runner line
   `runtime workloads on-failure exit 0 ends: executed`.
5. Delegated: 3 s after that, it still reads `exited` with `restarts` 0. Runner line `runtime
   workloads on-failure exit 0 not restarted: executed`.
6. Delegated: an `on-failure` workload of `say` that is stopped reads `stopped` within 5 s with
   `last_exit.cause: stop`. Runner line `runtime workloads on-failure stop: executed`.
7. Delegated: 3 s after that stop it still reads `stopped`, with `restarts` unchanged: the
   daemon's own signal is not a failure. Runner line `runtime workloads on-failure stop is not a
   failure: executed`.
8. Host unit `an_end_at_memory_max_is_a_failure_under_on_failure`: under `on-failure`, a run that
   ends with `WorkloadRunEnd.limit` true and exit code 0 is followed by a wait and a new run; the
   supervisor's observation between the two is the back-off one, which `WorkloadObservation`
   gains in this change. Red on main: `WorkloadObservation` has no such variant.
9. Daemon unit `a_limit_end_under_on_failure_reads_backoff_with_cause_limit`: the record that
   observation yields reads state `backoff` and `last_exit.cause: limit`. Red on main: the state
   `backoff` is not served.

### 2. Always

1. Delegated: an `always` workload of `probe sleep 1` is followed by a poll that reads `restarts`
   of at least 1 within 5 s. Runner line `runtime workloads always restarts after exit 0:
   executed`.
2. Delegated: a stop of that workload is followed by a poll that reads `stopped` within 5 s.
   Runner line `runtime workloads always stop: executed`.
3. Delegated: 4 s after that stop, past the 2,000 ms of the next back-off, it is still `stopped`
   with `restarts` unchanged. Runner line `runtime workloads always stays stopped: executed`.

### 3. Back-off and the bound

1. Host unit `the_backoff_doubles_from_1000_ms_to_60000_ms`: on a test clock, the waits before
   restarts 1 to 8 are 1,000, 2,000, 4,000, 8,000, 16,000, 32,000, 60,000 and 60,000 ms.
2. Host unit `a_run_of_workload_stable_ms_resets_the_backoff`: after three failed ends, a run of
   30,000 ms is followed by a wait of 1,000 ms.
3. Host unit `a_run_short_of_workload_stable_ms_keeps_the_backoff`: after three failed ends, a run
   of 29,999 ms is followed by a wait of 8,000 ms.
4. Host unit `the_99th_consecutive_end_backs_off_and_the_100th_fails`: on a test clock, after the
   99th consecutive end the observation is the back-off one, and after the 100th it is failed.
5. Host unit `no_spawn_follows_the_100th_consecutive_end`: the test's spawn counter stays at 100
   after the 100th end, for a test-clock minute past it.
6. Daemon unit `the_100th_consecutive_end_emits_workload_failed`: a supervisor observation of the
   100th consecutive end yields state `failed`, `restarts` 99, and exactly one `workload.failed`
   event, whose `refusal` is null (slice A's `workload.failed` for a refused relaunch carries
   the refusal code in `refusal`).
7. Host unit `a_start_after_the_bound_resets_its_backoff`: on a test clock, a supervisor made
   failed by its 100th consecutive end and then started waits 1,000 ms after its next failed
   end.
8. Daemon unit `a_crash_loop_writes_no_ledger_row`: after 10 restarts by policy, the subject's
   ledger holds as many rows as after the deploy (decision 7).
9. Daemon unit `restarts_counts_each_policy_restart`: after those 10 restarts, `restarts` is 10.
10. Daemon unit `a_policy_restart_event_names_the_deploy_as_its_cause`.

### 4. The restart route

1. Delegated: a restart of a running `say` workload is followed by a poll that reads `running`
   with the run counter one higher within 5 s. Runner line `runtime workloads restart route:
   executed`.
2. Delegated: after it, `restarts` is one higher. Runner line `runtime workloads restart route
   counts: executed`.
3. Daemon unit `a_restart_writes_one_ledger_row`: counted as § 3 item 8 counts, the subject's
   ledger holds exactly one more row after a restart of a running workload than before it.
4. Daemon unit `a_restart_whose_stop_fails_does_not_start`.
5. Daemon unit `a_restart_of_an_absent_workload_is_not_found`: 404 `workload.not-found`.

### 5. The lease

1. Delegated: a `say` workload with `lease_ttl` 1,000 is followed by a poll that reads `stopped`
   within 5 s. Runner line `runtime workloads lease expires: executed`.
2. Delegated: its `last_exit.cause` is `lease-expired`. Runner line `runtime workloads lease
   cause: executed`.
3. Delegated: `GET /v1/events` holds `workload.lease-expired` for it. Runner line `runtime
   workloads lease event: executed`.
4. Delegated: the cgroup of its run, read through its applied record, does not exist on the host.
   Runner line `runtime workloads lease leaves no cgroup: executed`.
5. Delegated: a get of it still answers the record (W8). Runner line `runtime workloads lease
   keeps the record: executed`.
6. Daemon unit `a_lease_expiry_is_an_operation_of_the_daemon`: the expiry is a ledger row under
   the daemon's actor, written before the driver's stop.
7. Delegated: a `say` workload with `lease_ttl` 2,000, renewed after 1,000 ms, still reads
   `running` 2,500 ms after its deploy. Runner line `runtime workloads lease renewed: executed`.
8. Daemon unit `a_renewal_of_an_absent_workload_is_not_found`: 404 `workload.not-found`. This
   story's extension of decision 10 to renewal (§ Decided by).
9. Wire unit `lease_ttl_takes_1000_and_refuses_999`: the deploy schema of this story's bundle
   accepts a spec with `lease_ttl` 1,000 and refuses one with 999. Red on main: the `0.33.0`
   schema refuses every `lease_ttl`, so the accepting half fails.
10. Wire unit `lease_ttl_takes_86400000_and_refuses_86400001`: the same schema accepts
    `lease_ttl` 86,400,000 and refuses 86,400,001. Red for the same reason.

### 6. The wire widening

1. Portable lane: a deploy with `restart: "on-failure"` answers 501 `workload.unserved`, where
   `0.33.0` answered 422. The portable case of § 2 item 5 of
   `story:host-driver-supervised-workload` changes to this answer in the same change.
2. Portable lane: a deploy with `lease_ttl` 1,000 answers 501 `workload.unserved`, where `0.33.0`
   answered 422. The case of § 2 item 6 of that story changes with it.
3. Regression guard, green on main and outside the red-on-main claim: wire unit
   `a_never_deploy_hashes_as_on_0_33_0` compares the request hash of one fixed deploy with
   `restart: "never"` and no `lease_ttl` with a hex literal in the test. The literal is computed
   on main (bundle `0.33.0`) before this change's first edit, and the commit that adds the test
   names the main commit it was computed on.

### 7. SDK

1. Delegated, `crates/b10x-substrate-sdk/tests/managed.rs`: a workload deployed through the builder
   with the `on-failure` policy on a program that exits 3 reads `restarts` of at least 1 within 4 s.
   It prints `sdk workload policy restart delegated: executed`, which `scripts/delegated-lane.sh`
   requires.
2. Delegated, same file: the client's `restart` call raises `restarts` by one. It prints `sdk
   workload restart call delegated: executed`, which the lane requires.
3. Delegated, same file: a workload deployed with `lease_ttl` 2,000 and renewed by the client's
   `renew_lease` after 1,000 ms still reads `running` 2,500 ms after its deploy. It prints `sdk
   workload lease renewed delegated: executed`, which the lane requires.

### 8. The bundle

1. `cargo xtask check-bundles 0.34.0` exits 0. On main it fails: no such source or bundle.
2. Its `bundle.json` names `0.33.0` as its predecessor
   (`story:contract-gate-predecessor-adjacency`). Should another bundle take `0.34.0` first, this
   story is revised to the next number before its implementation starts.
3. That `bundle.json` states `adds_routes: 2`.
4. `xtask/src/bundle/workloads.rs` holds `WORKLOAD_STABLE_MS` and
   `MAX_WORKLOAD_CONSECUTIVE_RESTARTS` each to its wire constant.
5. The same checker reads the `restart` enum of the deploy schema as exactly `["never",
   "on-failure", "always"]`.
6. `scripts/gate.sh` ends its `check-bundles` list with `0.34.0`.
7. Regression guard, green on main and outside the red-on-main claim: `bash scripts/gate.sh` exits
   0 with every released bundle byte for byte unchanged.
8. `xtask/src/bundle/workloads.rs`'s `INPUT_REFUSALS` holds the restart and the lease-renewal
   routes, each with `workload.not-found` (404), and `0.34.0` holds an HTTP vector of each route
   answering it; `check-bundles 0.34.0` exits 1 when either row or either vector is removed.

### 9. The lane

1. `scripts/delegated-lane.sh` lists every runner line above, and the three SDK lines of § 7.
2. `DELEGATED_CASES` and `PORTABLE_CASES` move by the function's counts, which the lane's sum
   assertion checks.
3. The policy function and each delegated SDK case of § 7 read an `Instant` at their first line.
   Before they return, each asserts that less than 60 s has passed, so a run past 60 s fails the
   case on the delegated lane, where `cargo test` kills nothing (`scripts/delegated-lane.sh:854`,
   `:776`). The policy function prints `runtime workloads policy elapsed <ms>`, and
   `scripts/delegated-lane.sh` requires that line. Red on main: neither the function nor the cases
   exist.

## Depends on

- `story:host-driver-supervised-workload`: the family, the routes, `0.33.0`.
- `story:sdk-drives-workload-routes`: the workload builder and client this story extends.
