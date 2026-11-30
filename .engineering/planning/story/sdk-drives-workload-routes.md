---
format: aep.planning-md/3
id: story:sdk-drives-workload-routes
kind: story
status: draft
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
revision: 6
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
  (`adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md:86-99`, `:163`).
  They land in two bundles. `story:host-driver-supervised-workload` (`0.33.0`) builds deploy,
  get, list, stop, start, delete, logs and the events `workload.deployed`, `.running`, `.exited`,
  `.failed`, `.stopping`, `.stopped` and `.deleted`, with `restart: never` alone.
  `story:a-workload-restarts-by-policy-and-ends-with-its-lease` (the next bundle) builds restart,
  lease renewal, `lease_ttl`, the policies `on-failure` and `always`, and the events
  `workload.backoff` and `workload.lease-expired`. Neither names an SDK call.
- ADR 0056 decision 10 puts `workload.unserved` (501) second, after the shape, on a deploy (`:173`).
- The SDK has 67 public async calls, none for a workload and none for an image
  (`grep -c "pub async fn" crates/b10x-substrate-sdk/src/lib.rs`). The image client is
  `story:oci-image-received-as-blobs-by-digest`'s. The host-process calls are their own story
  (`story:sdk-drives-host-process-routes`), which owns the helpers both clients share (lease
  renewal, log reads, event following).
- A lost answer is tested against a stub listener that checks the replayed operation
  (`crates/b10x-substrate-sdk/src/lib.rs:2863`). The delegated SDK cases are required by their lines
  in `scripts/delegated-lane.sh:776-778`; the SDK's integration tests are `tests/managed.rs`,
  `remote.rs`, `unrecorded.rs` and `adversary_review_0_24`.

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

- `crates/b10x-substrate-sdk/src/lib.rs`, `model.rs`: the client, the builder, the records and
  `Machine::workload_supervised()`.
- `crates/b10x-substrate-sdk/tests/managed.rs`: the cases against the shipped daemon.
- `scripts/delegated-lane.sh`: the SDK lines at `:776-778`.

## Domain relations

None: a client of routes another story defines.

## Tests stay fast

The cases run against the daemon that the test step builds once (`test-support/daemon_binary.rs`).
On the portable lane the deploy answers `workload.unserved`, so the call shapes and that refusal
are checked there. The lost answer is a unit case on a stub listener. The delegated case that runs
a workload is one function of `tests/managed.rs` on a tar image of a few kilobytes and a `sleep`
program; it starts the daemon once and stays under the 60 s per-test bound. It is timed before it
is added, and the test step stays within its 120 s budget.

## Acceptance

A caller of the SDK runs a workload from deploy to delete without writing a request by hand. Each
item is red today: the SDK has no workload call.

1. Delegated lane: an SDK test uploads a tar image with the SDK image client of
   `story:oci-image-received-as-blobs-by-digest`, deploys a workload on its digest through the
   builder, sees `running`, reads a line of its log, receives `workload.running` and, after a stop,
   `workload.stopped`, and deletes it. It prints `sdk workload delegated: executed`, and
   `scripts/delegated-lane.sh` requires that line.
2. Portable lane: a deploy is the SDK error carrying `workload.unserved`, and
   `Machine::workload_supervised()` is false; on the delegated lane it is true.
3. A unit case: a deploy whose first answer is dropped by a stub listener is retried, and the stub
   receives the same operation id and the same body twice. Delegated lane: a deploy sent twice with
   one operation id answers the same workload id, and the list holds one workload.
4. `bash scripts/gate.sh` exits 0.

## Depends on

`story:host-driver-supervised-workload` (the routes) and
`story:oci-image-received-as-blobs-by-digest` (the SDK image client that item 1 uploads with).
