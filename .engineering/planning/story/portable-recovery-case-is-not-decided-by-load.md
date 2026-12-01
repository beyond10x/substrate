---
format: aep.planning-md/3
id: story:portable-recovery-case-is-not-decided-by-load
kind: story
status: draft
title: The portable runner's recovery case is not decided by host load
summary: recovery.response-dropped reported operation-not-terminal once in a loaded gate and passed 4 of 4 alone; the scenario waits by a named bound.
owner: substrate
revision: 1
---
# Story: the portable runner's recovery case is not decided by host load

## Found

`portable_runner_certifies_the_shipped_daemon_and_keeps_no_credential` failed once in a full local
gate on 2026-12-01 with its `recovery.response-dropped` scenario reporting `operation-not-terminal`,
then passed 4 of 4 runs alone (1.9 s to 5.2 s). The gate ran under host load (found by the
implementation of `story:workload-spec-names-its-user-and-stop`; the change touches no recovery
code). A test whose verdict depends on load is a defect under the repository's test rules.

## Outcome

The scenario waits for the operation to become terminal by a bound it names, or reads a terminal
state it can wait for, so the verdict does not depend on how fast the host runs.

## Acceptance

1. With the host loaded (the daemon's request handling delayed by a test hook or the runner's
   clock slowed), the `recovery.response-dropped` scenario passes 20 of 20 runs. Red today: it
   reports `operation-not-terminal` under that delay.
2. The test stays under 60 s and its time is named in the change.
