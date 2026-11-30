---
format: aep.planning-md/3
id: story:delegated-lane-kills-a-test-at-60-s
kind: story
status: draft
title: The delegated lane kills a test at 60 s and fails past 120 s
summary: The delegated lane runs cargo test, which kills nothing; run it under a nextest profile that kills a test at 60 s, print the ten slowest tests and fail the step past 120 s.
owner: substrate
relations:
- informed_by: story:gate-test-step-ends-within-two-minutes
scope:
- confidence: cited
  path: .config/nextest.toml
- confidence: cited
  path: .github/workflows/release-lanes.yml
- confidence: cited
  path: scripts/delegated-lane.sh
revision: 2
---
# Story: the delegated lane kills a test at 60 s

## Where the requirement comes from

The test-budget rule of the collection this repository belongs to: no single test runs longer than
60 s; the runner kills a test past 60 s and counts it as failed; the step prints its ten slowest
tests; and the step fails when it runs over 120 s, locally and in CI. "A repository whose runner
does not kill a test at 60 s yet gets that change as its first budget story." In this repository
the gate's test step meets the rule (`story:gate-test-step-ends-within-two-minutes`); the delegated
lane does not.

## Found

- The gate's test step runs cargo-nextest under `.config/nextest.toml`, whose default profile
  kills a test at 60 s: `slow-timeout = { period = "30s", terminate-after = 2, grace-period =
  "0s" }` (`.config/nextest.toml:5`), with `global-timeout = "120s"` (`:4`). The gate prints its
  ten slowest tests with `xtask slowest-tests` (`scripts/gate.sh:92-102`).
- The delegated lane runs `cargo test`, not nextest. The runtime vectors run as `cargo test -p
  b10x-substrate-daemon --test runtime_vectors -- --nocapture` (`scripts/delegated-lane.sh:849`),
  and `require_executed` runs every other binary the same way (`:177`). The script holds about 20
  such `cargo test` calls (`grep -c 'cargo test' scripts/delegated-lane.sh`). `cargo test` kills
  no test, so one test that hangs holds the lane and the runner until the job's own timeout. The
  lane prints no slowest tests and has no bound on its own wall time.
- The lane runs on a hosted runner in `.github/workflows/release-lanes.yml` (`:122-127`) and
  locally as `bash scripts/delegated-lane.sh`.
- The lane decides that a case ran by grepping each case's `executed` line from the test output
  (`require_executed`, `:162-191`), so its runner must keep printing test output.
- Its wall time today was not measured for this draft.

## Outcome

Every test the delegated lane runs is killed at 60 s and counts as failed. The lane prints its ten
slowest tests whether it passed or failed. The lane's test step fails when it runs past 120 s.
This holds locally and on the hosted runner. Each case's `executed` line is still printed and
required by name.

## Scope

- `scripts/delegated-lane.sh`: each `cargo test` call becomes `cargo nextest run` under a lane
  profile, with `--no-capture` so the `executed` lines still reach the log. Then the slowest
  tests are printed, and a wall-time check covers the whole test step.
- `.config/nextest.toml`: a profile for the lane with the 60 s kill of the default profile and a
  JUnit path of its own.
- `.github/workflows/release-lanes.yml`: nothing beyond what the script does, if the script owns
  the bound.

## Tests stay fast

The checks below are one shell test of the lane's helper on a fixture binary of a few lines (a test
that sleeps past the bound, one that passes). It runs under 10 s and makes no network request.

## Acceptance

Each item is red on main: the lane runs `cargo test`, has no slowest-tests step and no wall-time
check.

1. A test the lane runs that sleeps 70 s is killed at 60 s, and the lane exits non-zero naming
   that test. Checked on a fixture test that sleeps past the bound, run through the lane's runner
   function.
2. A test killed that way is counted as failed in the lane's JUnit file.
3. The lane prints the ten slowest tests of its run after the run, whether the run passed or
   failed (`xtask slowest-tests --junit <lane junit>`, as `scripts/gate.sh:97` does).
4. The lane's test step exits non-zero when its wall time passes 120 s, and it prints the elapsed
   time it measured.
5. `require_executed` still finds every `executed` line it requires today, so the lane's output
   still lists each case by name.

## Not decided

- If the lane's wall time today is over 120 s, item 4 stays red until the slow cases are fixed.
  Raising the bound or splitting the step is not a fix. Each case over the bound gets its own
  story. The first measurement is this story's first step.
