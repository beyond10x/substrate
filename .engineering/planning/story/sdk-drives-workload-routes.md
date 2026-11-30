---
format: aep.planning-md/3
id: story:sdk-drives-workload-routes
kind: story
status: draft
title: The Rust SDK drives the workload routes
summary: 'A workload client in b10x-substrate-sdk: deploy, get, list, stop, start, restart, delete, logs, lease renewal and the workload events, keyed and replayed.'
owner: substrate
relations:
- decomposes: epic:oci-image-runs-rootless-on-the-host-driver
- depends_on: story:host-driver-supervised-workload
revision: 1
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
  `story:host-driver-supervised-workload` builds them on the wire and names no SDK call.
- The SDK has 67 public async calls and none for a workload
  (`grep -c "pub async fn" crates/b10x-substrate-sdk/src/lib.rs`). The host-process calls are
  their own story (`story:sdk-drives-host-process-routes`).

## Outcome

The SDK has a workload client. It deploys a spec built by a builder with every member of the
bundle: image, `argv`, `cwd`, `env`, `restart`, `limits`, `lease_ttl`, `labels`, apertures, and
the members of later stories as they land. It reads a workload and lists them, and it stops,
starts, restarts and deletes one. It reads the log ring, renews the lease and follows the
`workload.*` events of one workload. Every mutation carries an operation id and replays its stored
outcome on a retry, as the other clients of the SDK do. Each refusal of ADR 0056 decision 10
arrives as its code.

## Scope

- `crates/b10x-substrate-sdk/src/lib.rs`, `model.rs`: the client, the builder and the records.
- `crates/b10x-substrate-sdk/tests/` (the one integration-test binary of the crate).
- The public-items freeze of the SDK.

## Domain relations

None: a client of routes another story defines.

## Tests stay fast

The cases run against the daemon that the test step builds once (`test-support/daemon_binary.rs`)
on the portable lane. That lane answers `workload.unserved` without the fact, so the call shapes,
the refusals and the replay are checked there. The delegated cases that run a workload are one
function of the SDK delegated cases that `scripts/delegated-lane.sh` already runs, under 60 s.

## Acceptance

A caller of the SDK runs a workload from deploy to delete without writing a request by hand:

1. Delegated lane: an SDK test deploys a workload on an image, sees `running`, reads a line of its
   log, receives `workload.running` and, after a stop, `workload.stopped`, and deletes it.
2. Portable lane: a deploy is the SDK error carrying `workload.unserved`, and a stop of an absent
   id carries `workload.not-found`.
3. A deploy whose answer is lost is retried by the SDK with the same operation id, and the test
   sees one workload.
4. `bash scripts/gate.sh` exits 0.

## Depends on

`story:host-driver-supervised-workload`.
