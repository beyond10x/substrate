---
format: aep.planning-md/3
id: story:sdk-drives-host-process-routes
kind: story
status: draft
title: The Rust SDK drives the host-process routes
summary: 'Typed SDK calls for every /v1/processes route: start, observe, list, stop, renew, logs; requested by the weft maintainer.'
owner: substrate
relations:
- informed_by: epic:host-process-supervision
revision: 1
---
# Story: the Rust SDK drives the host-process routes

## Where the requirement comes from

The session that maintains the `weft` repository, 2026-11-28: weft drives `/v1/processes` (start,
stop, lease renewal, logs, listing, observation with listening sockets) as its workload adapter for
runs without isolation, and carries a small client of its own over the daemon's Unix socket until
the SDK has one. It does not wait on this story.

## Why

- The host-process family (ADR 0036) has been on the wire since bundle `0.20.0`, and its event
  stream since `0.24.0`.
- `crates/b10x-substrate-sdk` reaches only the event stream
  (`crates/b10x-substrate-sdk/src/transport.rs`, `/v1/processes/{}/events`); no typed call starts,
  stops, renews, lists, observes or reads the logs of a host process.

## What changes

Typed SDK calls for every `/v1/processes` route of the advertised bundle: start, get/observe
(including listening sockets where the record carries them), list, stop, lease renewal and logs,
with the named refusals as typed errors. No wire change.

## Acceptance

- Each `/v1/processes` route of the advertised bundle has one SDK call; a test in
  `crates/b10x-substrate-sdk` drives each against the shipped daemon on the delegated lane (start,
  observe running, renew, read logs, list, stop, observe ended) and against the portable lane
  (`process.host-unserved` as a typed error).
- A consumer can replace a hand-written client of these routes with the SDK calls without reading
  the bundle's schemas.
