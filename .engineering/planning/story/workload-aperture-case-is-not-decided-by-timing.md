---
format: aep.planning-md/3
id: story:workload-aperture-case-is-not-decided-by-timing
kind: story
status: draft
title: The workload aperture case connects once its listener is ready
summary: 'runtime_clean_room_supervises_workloads fails its aperture step 1 of 6 on main: the agent''s single connect is not accepted; a failed run leaves a run cgroup.'
owner: substrate
revision: 1
---
# Story: the workload aperture case connects once its listener is ready

## Found

`runtime_clean_room_supervises_workloads` fails at its aperture step ("the endpoint accepted no
connection", `crates/substrate-daemon/tests/runtime_vectors.rs:11323` on main 5f06ea9d2) in 1 of 6
delegated runs on main and 2 of 6 on the branch of `story:workload-spec-names-its-user-and-stop`
(measured 2026-12-01). The agent's second run makes one TCP connect with no retry and exits at once
(`test-support/image_archive.rs:81-88`); inferred, not verified: the run's aperture listener closes
before the host-side relay accepts the queued connection. A failed run leaves the agent's run
cgroup at teardown, because the panic comes before the case's stop.

## Outcome

The case's verdict does not depend on timing: either the relay keeps a connection accepted inside
the run until the host side takes it, or the program waits for its connection to be answered
before it exits. Whichever is the product's defect is fixed in the product.

## Acceptance

1. Twenty delegated runs of the function in a row pass the aperture step. Red today: 1 of 6 on main.
2. A unit or delegated case that delays the host-side accept (a test hook) still sees the
   connection. Red today if the inference above holds.
3. A panic in the function stops its workloads before teardown, so no run cgroup is left.
