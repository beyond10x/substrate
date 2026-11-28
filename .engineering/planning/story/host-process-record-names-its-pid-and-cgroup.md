---
format: aep.planning-md/3
id: story:host-process-record-names-its-pid-and-cgroup
kind: story
status: draft
title: The host-process record names its pid and its cgroup
revision: 2
---
# Story: the host-process record names its pid and its cgroup

## Where the requirement comes from

The session that maintains the `weft` repository, 2026-11-28 (its story
`ports-node-workloads-local`): `pid` and `cgroup` on the process record that `process.get` and the
listing answer. weft now derives the cgroup from the driver's naming of its process cgroups, which
is no contract.

## Why

- The host driver holds both values for every host process (ADR 0036); the wire record carries
  neither.
- A caller that reads its process's cgroup files, or attributes host observations to a process,
  must otherwise depend on driver internals, which invariant 4 forbids a client to read.

## What changes

A design note or an amendment to ADR 0036 first (invariant 8), then a successor bundle: two
read-only members on the closed process record.

- `pid`: the host pid of the process's first program while it runs; absent once the record is
  terminal. A host process has `confinement: none`, so its pid is not a confined run's secret.
- `cgroup`: the process cgroup's name relative to the delegated cgroup root, one path component,
  never a host path; absent where the record never had a cgroup.

Both are echoed by `process.get`, the listing and the record frames of the process event stream
where those carry the record. The Rust SDK's types follow (`story:sdk-drives-host-process-routes`
uses them where it is built after this story).

## Acceptance

- A started host process's record, read by `process.get` and by the listing, names a `pid` equal to
  the pid of the program that runs, and a `cgroup` whose `cgroup.procs` beneath the delegated root
  holds that pid.
- A terminal record carries no `pid`.
- No answer carries a host path; `cgroup` is one component.
- Earlier bundles unchanged; a client of the predecessor bundle reads the record as before.
