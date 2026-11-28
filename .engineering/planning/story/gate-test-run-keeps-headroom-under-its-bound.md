---
format: aep.planning-md/3
id: story:gate-test-run-keeps-headroom-under-its-bound
kind: story
status: draft
title: The gate's test run keeps headroom under its 120 s bound
revision: 2
---
# Story: the gate's test run keeps headroom under its 120 s bound

## Where the requirement comes from

The collection's test budget (§ *Tests stay fast* of its shared agent rules) and this repository's
*The test step's budget*: the run of `cargo nextest run --workspace --release --locked` ends within
120 s on the hosted runner, killed by `global-timeout`.

## Why

Measured on the hosted runner, 2026-11-28 (`gate-time: test run` and nextest's summary of the
`Gate: tests and Clippy` job):

- `main` at `b4d0e893`: 99.2 s, 3,994 tests.
- `main` at `3a4ff6f0`: 114.5 s, 3,994 tests (same test count, 15 s more on another runner).
- the images branch (PR #314) at `0991fe15`: 117.5 s, 4,051 tests.

Two more feature slices (workloads, inbound) each add test binaries and delegated-lane cases. The
next one over 120 s fails every pull request's gate, and the bound is not raised (*a run over 120 s
is a defect to fix, never a bound to raise*).

## What changes

Find where the run's time goes (the slowest binaries and tests from `xtask slowest-tests` and the
JUnit report, setup cost per test process, daemons started per test) and cut it, by the forms the
budget names: an expensive product made once per run, not per test; tests that wait for time made
to wait on an event; serial test groups only where needed.

## Acceptance

- On the hosted runner, three consecutive `main` gate runs report `gate-time: test run` at or under
  90 s, with the test count at least that of the run before the change.
- No test is removed to reach it unless the change names the test and the case that covers it.
- The ten slowest tests before and after are recorded in the change.
