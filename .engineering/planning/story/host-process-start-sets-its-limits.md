---
format: aep.planning-md/3
id: story:host-process-start-sets-its-limits
kind: story
status: draft
title: A host-process start sets its open-file limit and cgroup bounds
summary: Optional process.start limits (open files, cpu.max, memory.max, cpu.weight) applied before the first instruction; requested by the weft maintainer.
owner: substrate
relations:
- decomposes: epic:host-process-supervision
revision: 1
---
# Story: a host-process start sets its open-file limit and cgroup bounds

## Where the requirement comes from

The session that maintains the `weft` repository, 2026-11-28 (its stories
`ports-node-workloads-local` and `slot-node-single-rules`): a `process.start` input for the
open-file limit, and for `cpu.max`, `memory.max` and `cpu.weight`, so that the caller need not write
them into the process's cgroup after the start.

## Why

- A host process (ADR 0036) runs in a cgroup of its own; a caller that needs bounds writes the
  cgroup files after the start, which races the process's first instructions and needs the caller to
  know the cgroup path.
- No start input sets `RLIMIT_NOFILE`; a service that opens many sockets inherits the daemon's.

## What changes

A design note or ADR amendment to ADR 0036 first (invariant 8), then a successor bundle: optional
members on the host-process start, `limits: {open_files?, cpu_max?, memory_max?, cpu_weight?}`,
each bounded by a wire constant and by an operator ceiling in daemon configuration; applied before
the program's first instruction (the rlimit in the child before exec, the cgroup files before the
process joins the cgroup); echoed in the record; a value over the ceiling refused by name before
dispatch; a host without the controller refuses the member by name instead of ignoring it
(invariant 3).

## Acceptance

- A start with `open_files: 4096` runs a program that reads `RLIMIT_NOFILE` soft and hard 4096.
- A start with `memory_max` and `cpu_max` runs a program whose cgroup's `memory.max` and `cpu.max`
  hold those values from its first instruction; `cpu_weight` likewise.
- A value above the operator ceiling, and a member on a host without the controller, are refused by
  name before anything runs.
- The record echoes the applied limits.

## Not covered (recorded, not requested)

The consumer refuses by name a `run_as` other than the daemon's user and a privileged prestart step,
so a workload that needs either cannot run on a real node until Substrate serves one. Serving either
changes Substrate's privilege model (the daemon runs as one unprivileged user) and needs the
operator's decision before any story.
