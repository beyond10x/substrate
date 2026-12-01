---
format: aep.planning-md/3
id: story:sdk-drives-workload-routes
kind: story
status: implemented
title: The Rust SDK drives the workload routes
summary: 'A workload client in b10x-substrate-sdk: deploy, get, list, stop, start, delete, logs and the workload events, keyed and replayed; restart and lease renewal come with story:a-workload-restarts-by-policy-and-ends-with-its-lease.'
owner: substrate
relations:
- decomposes: epic:oci-image-runs-rootless-on-the-host-driver
- depends_on: story:host-driver-supervised-workload
- depends_on: story:oci-image-received-as-blobs-by-digest
- informed_by: story:sdk-drives-host-process-routes
scope:
- confidence: cited
  path: crates/b10x-substrate-sdk/src/lib.rs
- confidence: cited
  path: crates/b10x-substrate-sdk/src/model.rs
- confidence: cited
  path: crates/b10x-substrate-sdk/tests/managed.rs
- confidence: cited
  path: scripts/delegated-lane.sh
revision: 10
transitions:
- {from: "draft", to: "proposed", at: "2026-11-30T22:50:00Z", actor: "human:operator", revision: 8}
- {from: "proposed", to: "active", at: "2026-11-30T22:50:01Z", actor: "human:operator", revision: 9, decided_on: {"recorded":{"approval":1}}}
- {from: "active", to: "implemented", at: "2026-12-01T01:11:14Z", actor: "human:operator", revision: 10, decided_on: {"recorded":{"test_result":1,"approval":1}}}
---
# Story: the Rust SDK drives the workload routes

## Where the requirement comes from

Item 2 of `epic:oci-image-runs-rootless-on-the-host-driver`. The `weft` repository reaches
Substrate only through `b10x-substrate-sdk` (decision A6 of weft), and its `workloads` adapter
starts, stops, observes and follows a workload (its story `container-runtime-adapter`, outcome
items 1 to 3). The stakeholder is the session that maintains `weft`.

## Found

- ADR 0056 decision 3 serves deploy, get, list, stop, start, restart, delete, logs and lease
  renewal, and decision 9 adds the `workload.*` events
  (`adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md:95-108`,
  `:172`). Decision 2, amended 2026-11-30 (`:89-93`), cuts them into two bundles.
  `story:host-driver-supervised-workload` (`0.33.0`, on main) built deploy, get, list, stop, start,
  delete, logs and the events `workload.deployed`, `.running`, `.exited`, `.failed`, `.stopping`,
  `.stopped` and `.deleted`, with `restart: never` alone. The keyed mutations of `0.33.0` are
  `workloads.deploy`, `.stop`, `.start` and `.delete` (`contracts/substrate-wire/0.33.0/operations.json`).
  `story:a-workload-restarts-by-policy-and-ends-with-its-lease` (the next bundle) builds restart,
  lease renewal, `lease_ttl`, the policies `on-failure` and `always`, and the events
  `workload.backoff` and `workload.lease-expired`. Neither names an SDK call.
- ADR 0056 decision 10 (`:180-192`) orders the refusals of a deploy and names `workload.not-found`
  (404) and `workload.not-stopped` (409) for the other routes. `0.33.0` serves eleven of its codes,
  each with an HTTP vector under `contracts/substrate-wire/0.33.0/vectors/http/`:
  `request.schema-invalid` (422), `workload.unserved` (501), `workload.limit` (429),
  `workload.cpu-over-ceiling` (422), `workload.name-taken` (409), `image.not-found` (404),
  `image.archive-unserved` (501), `image.mount-target-absent` (422), `image.env-pwd-unserved`
  (422), `workload.not-found` (404) and `workload.not-stopped` (409).
- The SDK has 67 public async calls, none for a workload and none for an image
  (`grep -c "pub async fn" crates/b10x-substrate-sdk/src/lib.rs`). The image client is
  `story:oci-image-received-as-blobs-by-digest`'s. The host-process calls are their own story
  (`story:sdk-drives-host-process-routes`), which owns the helpers both clients share (lease
  renewal, log reads, event following).
- A lost answer is tested against a stub listener that drops the first answer, answers the
  reconciliation `GET /v1/ops/{op}` with 404 and checks that the replay carries the same body:
  `a_lost_mutation_response_reconciles_and_replays_the_same_operation`
  (`crates/b10x-substrate-sdk/src/lib.rs:2890`).
- The delegated SDK cases are required by `require_executed -p b10x-substrate-sdk managed` at
  `scripts/delegated-lane.sh:776`, with one case line each at `:777-779`. The SDK's integration
  tests are `tests/managed.rs`, `remote.rs`, `unrecorded.rs` and `adversary_review_0_24`.

## Outcome

The SDK has a workload client for the routes of `story:host-driver-supervised-workload`. It
deploys a spec built by a builder with every member of that story's bundle (`0.33.0`): image,
`argv`, `cwd`, `env`, `restart`, `limits`, `labels` and apertures. The restart policy is a
`#[non_exhaustive]` enum whose one variant is `Never`. The client reads a workload and lists them,
stops, starts and deletes one, reads the log ring, and follows the `workload.*` events of one
workload. Every mutation carries an operation id and replays its stored outcome on a retry, as the
other clients of the SDK do. Each refusal of ADR 0056 decision 10 that `0.33.0` serves arrives as
its code. `Machine` gains one accessor, `workload_supervised()`, for the fact of the workload
family.

Not in this story: the restart call, the lease renewal call, `lease_ttl` on the builder and the
policies `OnFailure` and `Always`. `story:a-workload-restarts-by-policy-and-ends-with-its-lease`
adds them with its routes, as any later story that adds a spec member adds its builder method.
This story therefore depends on `story:host-driver-supervised-workload` alone among the workload
stories, and the stories that read only the builder and the record need not wait for restart
policy.

## Scope

- `crates/b10x-substrate-sdk/src/lib.rs`, `model.rs`: the client, the builder, the records,
  `Machine::workload_supervised()`, and the unit cases of acceptance items 5 to 9 beside
  `a_lost_mutation_response_reconciles_and_replays_the_same_operation`.
- `crates/b10x-substrate-sdk/tests/managed.rs`: the portable case and the one delegated function.
- `scripts/delegated-lane.sh`: five case lines added to the SDK's `require_executed` at `:776`,
  next to its lines `:777-779`.

## Domain relations

None: a client of routes another story defines.

## Tests stay fast

- **Unit cases** (items 5 to 9) run in `src/lib.rs` on a stub Unix listener, as
  `a_lost_mutation_response_reconciles_and_replays_the_same_operation` does: no daemon, no
  network, each well under 1 s, in the gate test step under cargo-nextest, which kills a test at
  60 s (`.config/nextest.toml`: `slow-timeout` period 30 s, `terminate-after = 2`).
- **Portable case** (item 2) runs against the daemon that the test step builds once
  (`test-support/daemon_binary.rs`), where the deploy answers `workload.unserved`; it waits on no
  run.
- **Delegated cases** (items 1, 3, 4 and 10) are one function of `tests/managed.rs`,
  `delegated_workload_is_driven_from_deploy_to_delete`, on a tar image of a few kilobytes and a
  `sleep` program, against one daemon it starts once. Every poll reads the workload every 100 ms
  up to 5 s. The lane runs `cargo test`, which kills nothing, so the function reads an `Instant`
  at its first line and asserts before it returns that less than 60 s has passed (item 11).

Each case is timed before it is added; a time over 5 s is named in the change. The gate test step
stays within its 120 s budget.

## Acceptance

A caller of the SDK runs a workload from deploy to delete without writing a request by hand.
Items 1 to 11 are red today: the SDK has no workload call, no `workload_supervised()`, and none of
the functions or case lines named below exists. Item 12 is outside that claim: it is a regression
guard, green on main.

Delegated lines are printed by `delegated_workload_is_driven_from_deploy_to_delete` in
`crates/b10x-substrate-sdk/tests/managed.rs`. `scripts/delegated-lane.sh` lists each in the SDK's
`require_executed -p b10x-substrate-sdk managed` (`:776`), next to its lines `:777-779`, so the
lane exits 1 when one is not printed.

1. Delegated: the function uploads a tar image with the SDK image client of
   `story:oci-image-received-as-blobs-by-digest`, deploys a workload on its digest through the
   builder, sees `running`, reads a line of its log, receives `workload.running` and, after a stop,
   `workload.stopped`, and deletes it. Case line `sdk workload delegated: executed`.
2. Portable, `tests/managed.rs` `a_workload_deploy_is_unserved_by_name_without_the_fact`: against
   the daemon of the test step, `Machine::workload_supervised()` is false and a deploy is the SDK
   error carrying `workload.unserved` with status 501.
3. Delegated: before its first deploy the function reads `Machine::workload_supervised()` as true.
   Case line `sdk workload supervised delegated: executed`.
4. Delegated: the function's first deploy is sent twice under one operation id. Both answers name
   the same workload id, and `list` then holds exactly one workload. Case line `sdk workload
   deploy replay delegated: executed`.
5. Unit, `src/lib.rs` `a_lost_workload_deploy_response_replays_the_same_operation`: a stub listener
   drops the answer to a deploy and answers the reconciliation `GET /v1/ops/{op}` with 404. The
   stub receives the deploy twice with the same operation id and the same body, and the SDK
   returns the workload of the second answer.
6. Unit, `a_lost_workload_stop_response_replays_the_same_operation`: the same, for a stop.
7. Unit, `a_lost_workload_start_response_replays_the_same_operation`: the same, for a start.
8. Unit, `a_lost_workload_delete_response_replays_the_same_operation`: the same, for a delete.
9. Unit, `every_served_workload_refusal_arrives_as_its_code`: one table with one row per code of
   decision 10 that `0.33.0` serves, the eleven listed under Found. For each row a stub listener
   answers the SDK call of the row (a deploy, or a get for `workload.not-found`, or a delete for
   `workload.not-stopped`) with the status and error body of that code's `0.33.0` HTTP vector, and
   the SDK error carries that code and status. The table names each of the eleven codes, and the
   case fails when a row is missing.
10. Delegated: after the stop of item 1 and before its delete, the client's `start` is followed by
    a `get` poll that reads `running` within 5 s; `get` then answers that workload's id with
    `applied.run` 2 and `applied.image.digest` the uploaded digest, and `list` holds that id. A
    second stop precedes the delete. Case line `sdk workload start list get delegated: executed`.
11. Delegated: the function asserts that less than 60 s has passed before it returns, and prints
    `sdk workload elapsed <ms>`. `scripts/delegated-lane.sh` requires the prefix
    `sdk workload elapsed ` beside the four case lines above, as it requires
    `runtime workloads elapsed ` for the runtime vectors.
12. Regression guard, green on main and outside the red claim: `bash scripts/gate.sh` exits 0.

## Depends on

`story:host-driver-supervised-workload` (the routes) and
`story:oci-image-received-as-blobs-by-digest` (the SDK image client that item 1 uploads with).
