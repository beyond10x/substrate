---
format: aep.planning-md/3
id: approval-record:weft-approves-process-record-pid-and-cgroup-2026-11-28
kind: approval-record
status: draft
title: The consumer approves pid and cgroup on the process record
relations:
- decides: story:host-process-record-names-its-pid-and-cgroup
revision: 1
---
# Approval: the consumer approves the shape of pid and cgroup on the process record

## Who decided

The session that maintains the `weft` repository, stakeholder of
`story:host-process-record-names-its-pid-and-cgroup`, 2026-11-28 (operator decision of 2026-11-21:
the stakeholder of a request decides for the work it requested).

## The answer, quoted

"the shape fits (pid while running, absent once terminal; cgroup one component under the delegated
root; on get, listing and record frames)."

## What it settles

The story's *What changes* section stands as written. The ADR 0036 amendment and the successor
bundle still come before code (invariant 8).
