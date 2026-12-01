# Repository status

Release [0.29.0](https://github.com/beyond10x/substrate/releases/tag/0.29.0), published on 26 November 2026,
is the latest release. These lines were written with its release-prepare change, before its tag
existed: its commit, its tag-push run and the carrier of its lane records were not observed, and
the GitHub release states them. The release before it, `0.28.0`, is at commit `e7faf3b`
(2026-11-26: `git rev-parse --short=7 '0.28.0^{commit}'`), tag-push release run
[`45630566073`](https://github.com/beyond10x/substrate/actions/runs/45630566073).
Release `0.27.0` is at commit `c5f0b87`
(2026-11-25: `git rev-parse --short=7 '0.27.0^{commit}'`), tag-push release run
[`45505418264`](https://github.com/beyond10x/substrate/actions/runs/45505418264).
Release `0.26.0` is at commit `d0bd8be`
(2026-11-23: `git rev-parse --short=7 '0.26.0^{commit}'` and
`gh release view 0.26.0 -R beyond10x/substrate`). Its tag-push release run
[`45169990519`](https://github.com/beyond10x/substrate/actions/runs/45169990519) was refused in
its preflight and published nothing; the recovery dispatch
[`45170446961`](https://github.com/beyond10x/substrate/actions/runs/45170446961) published it.
Release `0.25.0` is at commit `ca9cdc4`, tag-push release run
[`45116015427`](https://github.com/beyond10x/substrate/actions/runs/45116015427), and release
`0.24.0` at commit `85da2e2`, tag-push release run
[`45025006989`](https://github.com/beyond10x/substrate/actions/runs/45025006989).
Release `0.29.0` advertises `substrate-wire/0.35.0` (`ADVERTISED_CONTRACT_BUNDLE` in
`crates/substrate-wire/src/lib.rs`). The release before it, `0.28.0`, advertised the same
bundle at its tag; `0.27.0` advertised `substrate-wire/0.28.0`. `cargo xtask check-docs` holds these lines, and
the two below that name the latest tag and release, to the workspace version. The rows below were
not observed again for `0.29.0`: each keeps the date and the release it states.

**Observed:** 2026-10-29 for every row that states that date and the command it was read from, on
`main` at `f2fd606` (`git rev-parse --short HEAD`), the commit tagged `0.16.1`; a row that states
2026-10-28 was last observed then, and a row that states no date was last observed 2026-09-15.
`0.16.1` was the latest release then (2026-10-29,
[0.16.1](https://github.com/beyond10x/substrate/releases/tag/0.16.1), tag-push release run
[`40949928365`](https://github.com/beyond10x/substrate/actions/runs/40949928365)). Tag `0.16.0` is
at `541cf55` and was not published (2026-10-29: `git ls-remote origin 'refs/tags/0.16.0*'` → peeled
`541cf55eb3efa7977aad6721f697668d1f029c28`): `main`'s gate on that commit,
[run 40911403183](https://github.com/beyond10x/substrate/actions/runs/40911403183), failed
`cargo xtask check-advisories` on RUSTSEC-2026-0418 (`libz-sys` 1.1.29), and release tags are
write-once. `0.16.1` is the first published release of everything listed under 0.16.0 in
[CHANGELOG.md](CHANGELOG.md), and moves `libz-sys` to 1.1.31.

## Current state

The scoped Git startup correction leaves Git metadata untouched when no Git sources are
configured; [Design23](docs/design/23-git-state-ownership.md) states the boundary. Its eight
disposable regressions were observed failing against the previous implementation and passing on
the correction. The complete workspace test suite also passes; the required full repository gate
is the publication bar. Configured-Git recovery, quota allocation and storage formats retain their
released behavior.

Phase 3 **lifecycle and recovery** is complete under the
[archived closure disposition](docs/reviews/archived/2026-08-14-phase-3-closure-review-disposition.md),
which records findings 1–39 closed. Phase 4 **direct byte plane** is complete
([ROADMAP.md](ROADMAP.md), [Plan 04](docs/plan/04-direct-byte-plane.md)): the model-free raw-pipe
session slice, the bounded read-only execution capsule, the pty session mode and proof-bound hosted
network attachment authority are green. Route closure happened in 0.3.0, which added the seven
pipe-session operations to 0.2.0's nineteen; 0.4.0 keeps those 26 and adds six execution-capsule
driver vectors without adding a route, 0.10.0 adds a terminal to the same 31 operations by growing a
field rather than a route family ([ADR 0019](adr/0019-pty-is-a-second-session-mode.md)), and 0.11.0
preserves those routes while adding two metrics routes plus hard writable-storage quota requests.
This is development conformance, not stable contract publication. Release `0.16.1` published,
keyless-signed, verified and anonymously read back the daemon, disposable MCP adapter, executor
image, the chart and the `0.25.0` development bundle, which adds the namespace driver's
`kubernetes` word, the `confinement.no-egress` fact and three `501` refusals (design 34 § 11),
after `0.24.0` (release `0.15.0`) added the host-process event stream (ADR 0036 S12). Release
`0.22.0` was the first to advertise `0.27.0`, which raises a run's apertures to eight, a deployment's
declared apertures to twelve and a start's read-only roots to eight (issue #236), after
`0.26.0` (release `0.18.0`) added design 30's confinement family and property facts, the optional
`sandbox.requires` and two `501` refusals (ADR 0048; [CHANGELOG.md](CHANGELOG.md), 0.22.0 and
0.18.0, read 2026-11-23). None of that makes the wire contract stable.

Production TLS 1.3 HTTPS/WSS transport is implemented in current source with explicit identity
files, atomic SIGHUP rotation and fail-closed hosted Identity admission. Five-minute opaque access
credentials are resolved over direct HTTPS for the exact audience and checked against each route
before durable admission. The Rust SDK now uses that listener through explicit roots, DNS identity,
per-request authority and proof-bound WSS. Release `0.15.0` shipped the node-bound Kubernetes
serving profile
([ADR 0046](adr/0046-kubernetes-serves-one-node-bound-daemon-per-stable-pod-address.md), accepted
2026-10-28) as the Helm chart `deploy/helm/substrate`, and the operational listener a daemon run
with `--ops-listen` serves probes and metrics on
([ADR 0045](adr/0045-operational-health-and-metrics-use-a-separate-listener.md)).

Release `0.16.1` adds the Kubernetes namespace driver
([ADR 0047](adr/0047-a-kubernetes-namespace-driver-serves-workspaces-on-pvcs-and-execs-as-pods.md),
[design 34](docs/design/34-kubernetes-namespace-driver.md)) as a development profile:
`--driver kubernetes` serves empty workspaces as a PersistentVolumeClaim with a keeper Pod. Up to
0.17.0 it refused every exec start `exec.sandbox-unavailable`, because its probe proved neither the
four Linux confinement facts nor `confinement.no-egress`; from 0.18.0 (ADR 0048, bundle `0.26.0`)
the probe publishes the families, whole-tree kill and no egress it observed and admits an exec on
them (`capability_snapshot`,
`crates/substrate-kubernetes/src/namespace/probe.rs`). `confinement.no-egress` needs each egress
attempt denied inside the Pod (`EPERM`, `EACCES`); a timeout (D333) or a missing route (D334) never
counts, so a plugin that drops denied packets silently keeps exec refused as in 0.17.0. On
kind the lane observed egress open (O3 did not hold) and one probe time out all three attempts;
no plugin that denies locally has been observed yet. Inferred, not verified: kind's plugin may
enforce NetworkPolicy only after a Pod's first moments. From 0.17.0 its lane's step 4 runs the
remote clean-room runner
`b10x-substrate-conformance` ([design 31](docs/design/31-remote-clean-room-conformance-runner.md);
[CHANGELOG.md](CHANGELOG.md), 0.17.0, read 2026-11-23). Docker and direct Firecracker drivers
remain unimplemented. None of these drivers is the `oci` or `pod` confinement adapter that shipped
in 0.12.0: an adapter serves the confinement API in substrate-host, a driver serves the whole wire
through the daemon
([ADR 0044](adr/0044-confinement-is-a-contract-family-served-by-declared-adapters.md) decision 8).
The observed development EKS nodes expose no KVM device or microVM RuntimeClass,
so Firecracker live conformance needs a dedicated KVM-capable node pool and is absent on the
current nodes.

The latest annotated tag is `0.29.0`, which did not exist when this line was written with the
release-prepare change: `git cat-file -p 0.29.0` and `gh release view 0.29.0 -R beyond10x/substrate`
state its commit and the carrier of its lane records. The rest of this paragraph was observed for
tag `0.26.0` at commit `d0bd8be`. Its message carries no lane record
(2026-11-23: `git cat-file -p 0.26.0`). The GitHub release names two carriers
(2026-11-23: `gh release view 0.26.0 -R beyond10x/substrate`, sections *Confinement lane*,
*Quota lane*, *Chart lane* and *Namespace lane*): the confinement record, 201 delegated cases, is
the annotation of the hosted `release-lanes.yml` run
[`45161004811`](https://github.com/beyond10x/substrate/actions/runs/45161004811), and the quota,
chart and namespace records (7 cases, 4 scenarios, 8 observations) are workflow inputs of the
recovery dispatch. Those three lines are the annotations of that same run's first attempt: its
confinement job failed once and was run again alone, and the release's preflight reads only the
latest attempt (`story:release-reads-lane-records-across-the-attempts-of-a-run`). That release and
[CHANGELOG.md](CHANGELOG.md) record its digests.

Tag `0.25.0` at commit `ca9cdc4` carries no lane record either
(2026-11-23: `git cat-file -p 0.25.0`). Its GitHub release names one carrier for all four records,
the annotations of the hosted `release-lanes.yml` run
[`45110787701`](https://github.com/beyond10x/substrate/actions/runs/45110787701)
(2026-11-23: `gh release view 0.25.0 -R beyond10x/substrate`: 189 delegated cases, 7 quota cases,
4 chart scenarios and 8 namespace observations). Tag `0.24.0` at commit `85da2e2` has the same
form, with the hosted run
[`45021659285`](https://github.com/beyond10x/substrate/actions/runs/45021659285).

Tag `0.16.1` is at commit `f2fd606`. Its message carries the four release
records for that commit: `Confinement-lane: … 182`, `Quota-lane: … 7`, `Chart-lane: … 4` and
`Namespace-lane: … 8` (2026-10-29: `git cat-file -p 0.16.1`). Its tag-push release run is
[`40949928365`](https://github.com/beyond10x/substrate/actions/runs/40949928365), and the GitHub
release [0.16.1](https://github.com/beyond10x/substrate/releases/tag/0.16.1) and
[CHANGELOG.md](CHANGELOG.md) record its digests.

The release before `0.16.1`, `0.15.0` at commit `0739628`, was published differently. Its tag-push release run
[`40811086903`](https://github.com/beyond10x/substrate/actions/runs/40811086903) and a first
recovery dispatch failed, and the protected-`main` recovery dispatch
[`40813559560`](https://github.com/beyond10x/substrate/actions/runs/40813559560) built that tagged
source, keyless-signed the images, the chart and the binaries' `SHA256SUMS` with the identity
`release.yml@refs/heads/main`, and published the GitHub release only after
`.github/workflows/gate.yml` had concluded `success` for the exact tagged commit in run
[`40809457086`](https://github.com/beyond10x/substrate/actions/runs/40809457086)
(2026-10-29: `gh release view 0.15.0 -R beyond10x/substrate`,
`gh run list -R beyond10x/substrate --workflow release.yml`).

| Area | State | Next proof |
|---|---|---|
| Source | the standalone public repository `beyond10x/substrate` (`git remote -v`), public under atlas ADR 0003 ([CHANGELOG.md](CHANGELOG.md), 0.2.1); the latest release is `0.29.0` (its commit was not read when this row was written with the release-prepare change); release `0.28.0` is at `e7faf3b`, 38 commits after `0.27.0` (2026-11-26: `git rev-list --count 0.27.0..0.28.0` → 38); release `0.27.0` is at `c5f0b87`, 110 commits after `0.26.0` (2026-11-25: `git rev-list --count 0.26.0..0.27.0` → 110); release `0.26.0` is at `d0bd8be`, 16 commits after `0.25.0` (2026-11-23: `git rev-list --count 0.25.0..0.26.0` → 16); release `0.25.0` is at `ca9cdc4`, 63 commits after `0.24.0` (2026-11-23: `git rev-list --count 0.24.0..0.25.0` → 63); release `0.24.0` is at `85da2e2`, 360 commits after `0.16.1` (2026-11-23: `git rev-list --count 0.16.1..0.24.0` → 360; header); release `0.16.1` is at `f2fd606`; the annotated tag `0.16.0` at `541cf55` is not published (header). `0.16.1` is **177 commits after `0.15.0`** (2026-10-29: `git rev-list --count 0.15.0..0.16.1` → 177). What it ships is listed under 0.16.0 and 0.16.1 in [CHANGELOG.md](CHANGELOG.md): the Kubernetes namespace driver (design 34, ADR 0047) with bundle `0.25.0`, the executor image, the `Namespace-lane:` and `Chart-lane:` release records, the execution profile `substrate-host-exec-v2`, the one-way state store schema 2, ESS 0.76.0, the host probe's socket-path fix and `libz-sys` 1.1.31 | keep the portable-document and credential invariants enforced — `cargo xtask check-links` and `cargo xtask check-secrets` are full-gate steps |
| CI | [`.github/workflows/gate.yml`](.github/workflows/gate.yml) runs `bash scripts/gate.sh tests` and `bash scripts/gate.sh static` as two parallel jobs on push to `main`, on pull request and on dispatch, and its `Full gate` job succeeds only when both phases did, so that check's status is the gate's own (read 2026-10-29). **Ruleset `main-requires-the-full-gate` (id 23425552, no bypass actors) requires that check on `main` (`gh api repos/beyond10x/substrate/rules/branches/main` → `required_status_checks` beside `creation`, `update`, `deletion`, `non_fast_forward` and the two email patterns); the legacy `GET …/branches/main/protection` still answers 404 `Branch not protected`, because rulesets are not branch protection.** The gate is also enforced at release time: [`.github/workflows/release.yml`](.github/workflows/release.yml) reads `gate.yml`'s own recorded conclusion for the exact commit from the Actions API and refuses to release a tag without a `success`. The first green run is [33275398365](https://github.com/beyond10x/substrate/actions/runs/33275398365). The delegated lane is **absent** there, never reported as passed: a hosted runner has neither bubblewrap nor a delegated cgroup subtree. That lane is a release condition rather than a gate step: `release.yml` refuses a tag with no recorded local run of `bash scripts/delegated-lane.sh` for the tag's own commit, taken from the annotated tag's `Confinement-lane:` trailer or from the `confinement_evidence` dispatch input, and checked against the commit and the `DELEGATED_CASES` the tagged source declares. It records that run; it does not execute the lane | give the delegated lane a runner that has both prerequisites and make it a required check, which would replace the recorded-run condition with an executed one |
| Release | release [0.24.0](https://github.com/beyond10x/substrate/releases/tag/0.24.0), tag-push run [`45025006989`](https://github.com/beyond10x/substrate/actions/runs/45025006989), publishes daemon `ghcr.io/beyond10x/b10x-substrate-daemon:0.24.0`, disposable MCP `ghcr.io/beyond10x/b10x-substrate-mcp:0.24.0`, executor image `ghcr.io/beyond10x/b10x-substrate-executor:0.24.0`, development bundle `ghcr.io/beyond10x/b10x-substrate-wire:0.27.0`, chart `oci://ghcr.io/beyond10x/charts/b10x-substrate` `0.24.0` and two x86_64 Linux binary archives with `SHA256SUMS` and `SHA256SUMS.sigstore.json` (2026-11-23: `gh release view 0.24.0 -R beyond10x/substrate`, body and assets); its four lane records are the annotations of hosted run `45021659285`. The rest of this row was observed for the earlier release [0.16.1](https://github.com/beyond10x/substrate/releases/tag/0.16.1), tag-push run [`40949928365`](https://github.com/beyond10x/substrate/actions/runs/40949928365), which published daemon `ghcr.io/beyond10x/b10x-substrate-daemon:0.16.1`, disposable MCP `ghcr.io/beyond10x/b10x-substrate-mcp:0.16.1`, the first executor image `ghcr.io/beyond10x/b10x-substrate-executor:0.16.1`, development bundle `ghcr.io/beyond10x/b10x-substrate-wire:0.25.0`, chart `oci://ghcr.io/beyond10x/charts/b10x-substrate` `0.16.1` and two x86_64 Linux binary archives under a signed `SHA256SUMS`, each keyless-signed and verified before the release is announced; their digests are the GitHub release's and [CHANGELOG.md](CHANGELOG.md)'s, not restated here. The tag records a confinement-lane run of 182 delegated cases, a quota-lane run of 7 cases, a chart-lane run of 4 scenarios and a namespace-lane run of 8 observations, all for `f2fd606` (2026-10-29: `git cat-file -p 0.16.1`); [AGENTS.md](AGENTS.md) § *Releases* lists what `release.yml` refuses. The previous release, [0.15.0](https://github.com/beyond10x/substrate/releases/tag/0.15.0), was published by the protected-`main` recovery dispatch [`40813559560`](https://github.com/beyond10x/substrate/actions/runs/40813559560) under the identity `release.yml@refs/heads/main` and published no executor image. The bundle remains development, not stable | retain write-once tags, anonymous readback and signature verification in every later release |
| Boundary | accepted: standalone, generic execution data plane, Flux-free ([ADR 0001](adr/0001-substrate-is-standalone-and-flux-free.md)) | ADR 0001's dependency half is now a gate step (`cargo xtask check-packages`); give ADRs 0002–0006 the same treatment in dependency and conformance tests |
| Wire contract | bundles 0.1.0–0.29.0 remain frozen and reproducible (`ls contracts/substrate-wire` → 29 directories; `scripts/gate.sh` runs `check-bundles 0.5.0` through `0.29.0`); release 0.28.0 advertises 0.29.0 (written before its tag existed) at inner `bundle.json` digest `65bde1870351dfb72d4431d2dd88f0f641e91cc814007d01e0a5250517539bfd` (`ADVERTISED_CONTRACT_BUNDLE_SHA256` in `crates/substrate-wire/src/lib.rs`, equal to `sha256sum contracts/substrate-wire/0.29.0/bundle.json`, read 2026-11-25), which adds no route, preserves the 45 routes of 0.28.0 (`contracts/substrate-wire/0.29.0/compatibility.json`) and publishes design 37's executable lists: `sandbox.exec_subpaths` and `sandbox.exec_denied_paths` on both starts and on the exec record, the fact `confinement.exec-denied-paths`, the snapshot's `withheld` and eight refusal codes; release 0.27.0 advertised 0.28.0 at inner `bundle.json` digest `2cf0b0bd5a96600f4fbc02d2f98c3c76d839e3926399535487bc41f29e219e78` (`sha256sum contracts/substrate-wire/0.28.0/bundle.json`, read 2026-11-24), which adds no route, preserves the 45 routes of 0.27.0 (`contracts/substrate-wire/0.28.0/compatibility.json`) and publishes ADR 0053's result bound: the required fact `operation.result-max-json-bytes`, the refusal `operation.result-limit` and the error `operation.result-unrecorded`; release 0.24.0 advertises 0.27.0, first advertised by release 0.22.0, at inner `bundle.json` digest `b55318e0570a116776839f2bf105f017737b642cbd71027d1fe5d20e785ff3b7` (`ADVERTISED_CONTRACT_BUNDLE_SHA256` in `crates/substrate-wire/src/lib.rs`, equal to `sha256sum contracts/substrate-wire/0.27.0/bundle.json`, read 2026-11-20), which adds no route, preserves the 45 routes of 0.26.0 (`contracts/substrate-wire/0.27.0/compatibility.json`) and moves three bounds: `MAX_EGRESS_APERTURES` 8, `MAX_DEPLOYMENT_EGRESS_APERTURES` 12 for the `exec.egress-apertures` fact list, `MAX_READ_ONLY_ROOTS` 8 (ADR 0013 and ADR 0010 amendments, issue #236); 0.26.0 added design 30's ten `confinement.family.*` and seven `confinement.*` property facts, the optional `sandbox.requires` on both starts with its applied echo, an optional applied `cgroup` and the refusals `confinement.family-unserved` and `confinement.fact-unserved` (ADR 0048); 0.25.0 added the `kubernetes` driver word, the `confinement.no-egress` fact and the refusals `exec.inline-capsule-unserved`, `exec.signal-unserved` and `workspace.adopt-unserved` (design 34 § 11). release 0.16.1 published 0.25.0, and release 0.15.0 published 0.24.0 (2026-10-29: `git cat-file -p 0.16.1`, `gh release view 0.15.0 -R beyond10x/substrate`) | notify consumers of the source promotion and do not describe either development bundle as stable |
| Drivers | Linux host driver implemented; absent delegation keeps exec, resource-accounting and project-quota facts absent and answers named `unserved` refusals rather than degrading; the delegated execution lane runs only when given `SUBSTRATE_VECTORS_CGROUP_ROOT`, and project quotas require a separately provisioned filesystem and exclusive ID range. Their seven `real_quota_*` cases are `#[ignore]`d (`grep -c 'fn real_quota_' crates/substrate-host/src/git/quota_tests.rs` → 7) and run only through [`cargo xtask quota-lane`](xtask/src/quota_lane.rs), which refuses by name when `SUBSTRATE_TEST_QUOTA_ROOT` or `SUBSTRATE_TEST_PROJECT_QUOTA_IDS` is missing or the backing mount carries no project quotas; `cargo xtask quota-fixture run` provisions that fixture in a container and runs the lane. `scripts/delegated-lane.sh` closes with `cargo xtask quota-lane --inventory`, because the cases are outside `DELEGATED_CASES`. A release requires a recorded `Quota-lane:` run beside the `Confinement-lane:` run; release 0.16.1 records `f2fd606… 7 2026-10-29T20:06:51Z` (2026-10-29: `git cat-file -p 0.16.1`). The Kubernetes namespace driver (`crates/substrate-kubernetes`), released in 0.16.1 as a development profile, publishes only what its probe proved: `workspace.guarded-io`, `workspace.openat2-beneath`, `workspace.atomic-replace` and `exec.argv-only`, never the four Linux confinement facts; up to 0.17.0 it refused every exec start `exec.sandbox-unavailable`, and from 0.18.0 it also publishes the confinement families, `confinement.whole-tree-kill` and `confinement.no-egress` it observed and admits an exec on them, only where the network plugin denies egress inside the Pod (a timeout never proves no egress, D333; kind's plugin drops silently, so exec there stays refused as in 0.17.0); its lane is the *Kubernetes namespace lane* row | give both lanes a runner with their prerequisites and make them required checks, which would replace the recorded-run conditions with executed ones |
| Confinement adapters | the confinement contract family of [ADR 0044](adr/0044-confinement-is-a-contract-family-served-by-declared-adapters.md) (atlas ADR 0109) is substrate-host's API, not the wire: the `local`, `linux`, `macos`, `systemd`, `oci` and `pod` adapters shipped in 0.12.0, 0.13.0 and 0.14.0 extended them, and 0.15.0 added piped standard input and live output ([design 32](docs/design/32-adapter-stdin-and-live-output.md), facts `stdin_pipe` and `output_live`; 2026-10-29, [CHANGELOG.md](CHANGELOG.md)); the contract is the ESS domain `substrate.confinement` in [`spec/confinement/`](spec/confinement), whose suite's count is the *Executable specification* row's. `oci` proves `stdin_pipe` only on the runtime flavor, server version and client version its lane pinned, (Docker, 29.7.2, 29.7.2) (`OCI_STDIN_PINNED` in `crates/substrate-host/src/confinement/oci.rs`), and `pod` refuses both facts by name. `story:adapter-stdin-pipe` and `story:adapter-live-output` are `implemented` (2026-10-29: `aep plan artifact list`). The `pod` adapter is not the Kubernetes namespace driver; the two share only `crates/substrate-kubernetes-client`. Unreleased: `linux`, and `systemd` around it, hold a run to an executable allow-list ([design 35](docs/design/35-executable-lists.md), fact `exec_subpaths`) and to a deny-list beside it (fact `exec_denied_paths`, which `macos` renders as Seatbelt deny rules; they ran in the hosted `Host crate on macOS` check on 2026-11-21 and on no workstation, and how Seatbelt matches a deny entry in another letter case on a case-insensitive volume is not verified) through the helper `crates/substrate-exec-gate`, proved only where `HostConfig.exec_gate` names it, on Landlock ABI 2 and `ext4`, `overlay` or `tmpfs`; no wire start carries a list and the daemon publishes no `confinement.exec-subpaths`, and `exec_denied_paths` has no wire property. Its cases run in `scripts/delegated-lane.sh` only (the `exec` lines of `ess_confinement_linux`, `adversary_exec_lists`, `security_exec_gate`) | publish adapters and facts on the wire only through a successor bundle, as ADR 0044's consequences state |
| Security | `openat2` beneath/no-link/no-mount I/O, atomic replacement, cleared/shaped environment, namespace no-egress, pids/memory+swap plus cumulatively observed CPU cgroup bounds, backend-identity-bound capability snapshots, output draining, timeout, whole-tree kill, exact capsule-byte verification, read-only `/runtime`, separate writable `/workspace`, owner-private durable state, and bounded normal/restart capsule cleanup are enforced; static-bearer TCP is loopback-only and explicitly development-only; production network transport is TLS 1.3 with owner-safe identity material, atomic rotation, online exact-audience Identity admission and one-use key/channel-bound WSS attachment authority | retain negative hosted-auth and session-authority conformance without weakening the inline capsule proof |
| Stack integration | trust, session, event, federation, and contract-release seams accepted in umbrella ADRs 0015–0019; the planning store carries dependency-gated remote-serving, Kubernetes, Docker and Firecracker tracks. `epic:remote-serving`, `epic:kubernetes-deployment-and-driver`, `epic:confinement-contract-family` and `epic:container-driver-entry` are `active`, `epic:firecracker-driver` is `proposed`; [design 31](docs/design/31-remote-clean-room-conformance-runner.md) (remote clean-room runner) is implemented as `crates/b10x-substrate-conformance` and its story `story:remote-clean-room-conformance` is `active` (2026-10-30: `aep plan artifact list`) | accept each track's design/ADR and environment gate before capability code; keep product policy outside Substrate |
| Kubernetes serving | the node-bound profile of [ADR 0046](adr/0046-kubernetes-serves-one-node-bound-daemon-per-stable-pod-address.md) is the Helm chart [`deploy/helm/substrate`](deploy/helm/substrate), released in `0.15.0` and again in `0.16.1`; `cargo xtask chart-lane static` and `cargo xtask chart-lane cluster` hold it, and the hosted cluster lane on kind reports the four execution-enabled scenarios absent (2026-10-29: `gh release view 0.15.0 -R beyond10x/substrate`). Release 0.16.1 adds `chart-lane cluster --node-profiles`, which runs those four locally and prints the `Chart-lane:` record a release now requires; the tag records `Chart-lane: f2fd606… 4 2026-10-29T20:15:29Z` (2026-10-29: `git cat-file -p 0.16.1`). `story:node-bound-kubernetes-serving-profile` and `story:chart-lane-local-execution-record` (K9 C) are `implemented`. The namespace driver of [ADR 0047](adr/0047-a-kubernetes-namespace-driver-serves-workspaces-on-pvcs-and-execs-as-pods.md) is released in 0.16.1 to [design 34](docs/design/34-kubernetes-namespace-driver.md) (`approval-record:design-34-accepted`), a development profile: workspaces are served, and from 0.18.0 an exec is admitted only on the confinement its probe observed; `story:kubernetes-namespace-driver-entry-gate` is `implemented` and `story:kubernetes-namespace-workspace-and-exec-slice` is `active` (2026-10-29: `aep plan artifact list`) | prove `confinement.no-egress` on a cluster whose network plugin enforces the default-deny policy before any exec is admitted |
| Kubernetes namespace lane | the tag `0.16.1` records `Namespace-lane: f2fd606… 8 2026-10-29T20:30:45Z` for its own commit (2026-10-29: `git cat-file -p 0.16.1`). The run detailed here is the earlier one at `df7c6f5`: 2026-10-29, `cargo xtask namespace-lane observe` on its own kind cluster, 1107 s: `Namespace-lane: df7c6f57709cd03786ce271d5d5cd5e302022688 8 2026-10-29T10:40:20Z`. O2, O4, O6, O8 and O10 held; O1, O3 and O7 ran and did not hold. Steps 3 to 7 against the shipped daemon with `--driver kubernetes` on its Unix socket: the vectors' namespace lane passed 56 of `NAMESPACE_CASES` 56; both foreign-object cases, the `workspace.capacity` quota, the `privileged` startup refusal and 14 Role-verb cases passed; after cleanup, only the released Lease stayed labelled and the cluster-scoped inventory was unchanged. Absent, each with its reason: the clean-room runner (D186), the 4 exec-dependent cases (no `confinement.no-egress` on kind, O3), and Role without `persistentvolumeclaims list` or `networkpolicies get` (no driver path uses either verb) | TLS with the Identity stub instead of the Unix socket; the exec cases on a cluster where O3 holds |
| Executable specification | ESS 0.99.2 (`spec/ess-inputs.yaml`, `ESS_VERSION` in `.github/workflows/gate.yml`); the accepted-operation ledger suite holds 14 synthesized scenarios, host processes 92 synthesized with 26 refusals (113 executed, all passed), workspaces 23 (23 passed) and confinement 79 (79 passed); the committed suites and CLI contract are current (2026-11-23: `cargo xtask check-ess`) | never describe these bounded projections as full service conformance |
| Implementation | the phase-4 raw-pipe slice has distinct durable session identity, session-native lifecycle operations, one scoped Unix-WebSocket attachment, atomic terminal/restart projection and verified execution capsules, proven by [`crates/substrate-daemon/tests`](crates/substrate-daemon/tests) — `pipe_session.rs`, `websocket.rs`, `contract_vectors.rs`. A pty is a second **mode** on that same slice, with the controlling terminal acquired inside the sandbox after bubblewrap's `setsid`; the delegated lane of [`runtime_vectors.rs`](crates/substrate-daemon/tests/runtime_vectors.rs) drives an interactive shell through one — echo, a resize the child reads back with `TIOCGWINSZ`, and whole-tree cleanup on attachment loss — and the portable lane proves `session.pty-unserved`. The delegated model-free harness lane with correlated hook evidence is a recorded prior observation ([Plan 04](docs/plan/04-direct-byte-plane.md)), not something this repository re-runs in its own gate | retain the raw-pipe, capsule and terminal evidence while adding only separately gated authority and release work |
| Rust SDK | release 0.24.0 verifies the promoted 0.27.0 name and inner digest, as release 0.16.1 verified the 0.25.0 pair (`CONTRACT` and `CONTRACT_SHA256` in `crates/b10x-substrate-sdk/src/model.rs`, which take `ADVERTISED_CONTRACT_BUNDLE` and its digest from `substrate-wire`, read at tag `0.24.0` on 2026-11-23) before serving an operation; sends session requests only to `/v1/sessions`; exposes typed guarded-file, Git-baseline/change-set, PTY, metrics, snapshot, event, host-process event stream (`Client::process_events`, released in 0.15.0) and bounded-output APIs; preserves optional capability facts; accepts caller ids on every mutation; serializes SDK observations; supervises an external or linked daemon; and connects remotely over explicit-root TLS 1.3 HTTPS/WSS with per-request Identity authority and fresh proof-bound session authority | retain local/remote parity and distribute the SDK from source rather than crates.io |
| MCP test surface | current source provides a private SDK-only `substrate-mcp` stdio binary with bounded JSONL, a closed tool/resource vocabulary, exact refusal projection, caller operation ids, per-instance authority tracking and ordered cleanup; portable and delegated shipped-binary lanes plus a manual real-Codex run prove the intended harness surface; release 0.16.1 publishes its separately signed image, whose digest the GitHub release records | keep HTTP, OAuth and production ingress absent |

## Repository facts

Each fact names the file, test or script that proves it, so a reader can re-check it rather than
trust this page.

- The Rust workspace has five source-distributed runtime packages — `b10x-substrate-wire`,
  `b10x-substrate-store`, `b10x-substrate-host`, `b10x-substrate-daemon` and
  `b10x-substrate-sdk` — plus non-publishable MCP and tooling packages
  ([`Cargo.toml`](Cargo.toml), `[workspace] members`). Every member sets `publish = false`;
  `cargo xtask check-packages` checks that closed posture plus exact internal release versions,
  package names, SPDX metadata, READMEs and public documentation targets, and refuses a Flux
  dependency (invariant 1) or a `beyond10x` Git dependency (invariant 2) in any dependency table of
  any manifest — its `a_flux_dependency_is_refused` and `a_beyond10x_git_dependency_is_refused`
  tests prove each refusal fires. Consumers use a local
  path or exact Git revision; tagged releases publish GitHub and GHCR artifacts, not crates.io.
  0.29.0 is the current development bundle and every earlier bundle
  directory is frozen; [`scripts/gate.sh`](scripts/gate.sh) runs the four Python bundle checkers
  plus bounded-parallel `cargo xtask check-bundles` for 0.5.0 through 0.29.0 on every invocation, so a green
  gate is evidence that all twenty-nine still hold. 0.5.0 is the first bundle whose checker is a `cargo xtask` verb
  rather than a Python script; the four frozen pairs stay Python as the reproducibility proof of the bundles they
  froze. The one recorded exception to immutability is the 2026-08-24 brand rename, which
  re-rendered every bundle in place (AGENTS.md invariant 6). No development bundle becomes a stable
  release merely through packaging, signing or OCI publication; atlas ADR 0019 governs stability.
- **Egress is destination-bound and operator-declared.** Ordinary execution still has no egress;
  where an operator declares `--egress-aperture <name>=<host>:<port>/tcp` and the mechanism verifies
  in a throwaway sandbox at startup, a run may select it **by name** and reach that one pinned
  address. The sandbox namespace still has loopback and no other interface — the aperture is a
  listening socket inside it, served by a per-run forwarder in the run's own cgroup
  ([`crates/substrate-host/src/egress.rs`](crates/substrate-host/src/egress.rs), ADR 0013). The
  mechanism cases in `egress::tests` run wherever bubblewrap is present; the delegated lane's
  aperture cases in
  [`crates/substrate-daemon/tests/runtime_vectors.rs`](crates/substrate-daemon/tests/runtime_vectors.rs)
  are **absent** without `SUBSTRATE_VECTORS_CGROUP_ROOT`, never reported as passed.
- **A declared aperture can carry a byte ceiling, and it stops the bytes.**
  `--egress-aperture <name>=<host>:<port>/tcp/max=<size>` bounds `to_destination + from_destination`
  for one run; the relay stops relaying at the ceiling and the parent's 1 ms supervision loop ends
  the run and names the refusal `exhausted` / `exec.aperture-byte-limit` on the exec observation
  ([`crates/substrate-host/src/egress.rs`](crates/substrate-host/src/egress.rs),
  [`crates/substrate-host/src/process.rs`](crates/substrate-host/src/process.rs), ADR 0014). An
  aperture declared without the term passes what it always passed, and a request that carries a
  ceiling is refused `exec.aperture-ceiling-in-request`. The mid-run cases are in the delegated
  lane and are **absent** without `SUBSTRATE_VECTORS_CGROUP_ROOT`.
- **A credential reaches a confined run as a sealed `memfd` and as nothing else.** Where an operator
  declares `--secret-slot <name>=<path>` and the probe proves sealing and descriptor pass-through, a
  start names the slot and the descriptor it must arrive at
  ([`crates/substrate-host/src/secrets.rs`](crates/substrate-host/src/secrets.rs), ADR 0012). The
  delegated lane proves it against the shipped binary: the confined child reads the value from the
  declared descriptor and returns a digest of it, reads back the declared seal set, holds exactly
  stdio plus its slot, and the value is in no captured argv, environment, stdout, stderr, event,
  ledger row, applied record, refusal body or daemon diagnostic; `/proc/<daemon>/fd` holds no slot
  `memfd` while the child is still running. Those cases are **absent** without
  `SUBSTRATE_VECTORS_CGROUP_ROOT`; the portable lane asserts `exec.secret-slots-unserved` instead.
- No Flux package, type or checkout is required: `flux` appears in no
  [`Cargo.lock`](Cargo.lock) package and nowhere under [`crates/`](crates), as
  [ADR 0001](adr/0001-substrate-is-standalone-and-flux-free.md) requires.
- The clean-room runner
  [`crates/substrate-daemon/tests/runtime_vectors.rs`](crates/substrate-daemon/tests/runtime_vectors.rs)
  spawns the shipped daemon binary, drives it over its Unix socket and prints its case inventory
  under `cargo test -- --nocapture`. Its portable lane proves the typed refusal without
  confinement; its delegated lane, selected by `SUBSTRATE_VECTORS_CGROUP_ROOT`, adds bounded
  exec, capacity pressure, trapped TERM, output durability, and idle-time whole-cgroup lease
  expiry.
- The Rust tests prove provisional dispatch before host mutation, full first-terminal-wins behaviour
  across signal and expiry, exact post-commit event effects, subject-local wake hints,
  restart-to-unknown without redispatch, observed-effect and store-failure recovery, real WebSocket
  limits, capped fair maintenance across reopen, lease clocks, symlink escape refusal, and strict
  minimum host limits. `cargo test --workspace --release --locked` is the command that counts them; this page
  does not restate the number.
- All twenty-eight bundle trees classify every JSON document and meta-validate their declared Draft 2020-12
  schemas with the pinned standards validator. Semantic relations and fixed authorities are checked
  offline, and `cargo xtask check-json` ([`xtask/src/json.rs`](xtask/src/json.rs)) carries the
  negative tests proving unclassified JSON, invalid payloads, invalid schemas and invalid
  authority targets fail closed.
- Runtime SQLite and guarded filesystem calls use separately bounded 16-slot blocking lanes
  (`blocking_slots` in `crates/substrate-host/src/lib.rs`, `blocking_store_slots` in
  `crates/substrate-daemon/src/app/service.rs`, both `Semaphore::new(16)`);
  saturation tests prove unrelated async work remains schedulable. Snapshot GC bounds metadata,
  cascade-owned items and expiry markers while preserving expired-versus-never-found behaviour
  (`snapshot_gc_bounds_materialized_rows_and_preserves_expired_posture` in
  `crates/substrate-store/src/tests.rs`).
- Workspace cleanup advances in descriptor-relative 4,096-item batches
  (`DESTROY_BATCH_ITEMS` in `crates/substrate-guarded/src/fs.rs`) without a total depth or item
  ceiling. Durable
  `destroying` blocks exec start and is automatically resumed after restart under fixed,
  subject-scoped lock stripes until the original destroy operation terminalizes
  (`destroying_workspace_refuses_exec_after_restart_and_replays_stably` and
  `crash_after_destroying_resumes_cleanup_and_terminalizes_original_operation` in
  `crates/substrate-daemon/tests/contract_vectors.rs`).
- A workspace root may be a directory the operator already owns, served after an explicit
  `workspace.adopt` (ADR 0035, bundle `0.19.0`): the adopted row gets a minted `ws_…` id and
  records the directory's `root_name` and `origin: adopted`, so `exec.start` keeps its `ws_`
  predicate and addresses the adopted workspace by that id. The clean-room runner
  (`crates/substrate-daemon/tests/runtime_vectors.rs`, `check_adopted_workspace`) adopts a
  directory without the `ws_` prefix through the shipped daemon, refuses out-of-set names before
  dispatch, and destroys it leaving its files; on the delegated lane it runs an exec in it and
  runs the isolation cases (`check_confined_isolation`) against it as well as against a created
  workspace.
- Outside its composition root the daemon names nothing from `substrate_host` except the `Driver`
  trait (`pub trait Driver` in `crates/substrate-host/src/lib.rs`) and the types that trait's
  signature forces on a
  caller, asserted by
  [`crates/substrate-daemon/tests/driver_port.rs`](crates/substrate-daemon/tests/driver_port.rs).
- The toolchain is pinned, not floating: [`rust-toolchain.toml`](rust-toolchain.toml) declares the
  channel, and `cargo xtask check-toolchain` fails the gate unless it, the `rust-version` in
  [`Cargo.toml`](Cargo.toml) and the [`Dockerfile`](Dockerfile) builder tag agree.
- Workloads, images, volumes, endpoints and the Docker and Firecracker drivers are
  absent from the wire rather than stubbed: `contracts/substrate-wire/0.4.0/operations.json` closes
  26 operations and none of them is one of those — and `contracts/substrate-wire/0.10.0/operations.json` closes
  31, preserving 0.9.0's v1 and v2 routes because a terminal arrived as a `mode` field rather than as a route family;
  `contracts/substrate-wire/0.24.0/operations.json` closes 45 and none of them is one of those
  either (2026-10-29). The Kubernetes namespace driver adds no route: `0.25.0` preserves those 45
  and adds only the `kubernetes` driver word, the `confinement.no-egress` fact and three refusals
  (`contracts/substrate-wire/0.25.0/compatibility.json`), and `0.26.0` preserves them again, adding
  design 30's facts, `sandbox.requires` and two refusals
  (`contracts/substrate-wire/0.26.0/compatibility.json`), and `0.27.0` preserves them once more,
  moving only the aperture and read-only-root bounds
  (`contracts/substrate-wire/0.27.0/compatibility.json`), and `0.28.0` preserves them, adding
  the result bound of ADR 0053 (`contracts/substrate-wire/0.28.0/compatibility.json`), and `0.29.0` preserves them, adding the executable lists of design 37 (`contracts/substrate-wire/0.29.0/compatibility.json`). Git workspace sources are no longer absent: 0.16.0 added the conditional
  `workspace.git` capability and the two Git observation routes. Workloads are no longer absent either:
  `0.33.0` adds the seven workload routes of ADR 0056's first slice, served on the host driver
  (`contracts/substrate-wire/0.33.0/compatibility.json`), and `0.34.0` adds restart by policy, the
  restart route and the lease (`contracts/substrate-wire/0.34.0/compatibility.json`), and
  `0.35.0` adds a workload's user and its stop signal and grace
  (`contracts/substrate-wire/0.35.0/compatibility.json`). The
  development session is the sole phase-4 byte-plane slice, in two modes: raw pipes under
  [ADR 0007](adr/0007-protocol-processes-use-raw-pipe-sessions.md) and a terminal under
  [ADR 0019](adr/0019-pty-is-a-second-session-mode.md).

## How this page is refreshed

Re-run these and take every count from their output; none of the numbers above is written by hand.

```console
git describe --tags --abbrev=0                       # the tag named in the Source row
bash scripts/gate.sh                                 # the whole bar for main, in one command
python3 scripts/check-contract-bundle.py             # 0.1.0 counts
python3 scripts/check-contract-bundle-0.2.0.py       # 0.2.0 counts
python3 scripts/check-contract-bundle-0.3.0.py       # 0.3.0 counts
cargo xtask check-bundle 0.29.0                     # the current Wire contract row
cargo xtask check-ess                                # the Executable specification row's counts
aep plan artifact list                               # every artifact status named above
cargo test --workspace --release --locked -- --nocapture       # the clean-room case inventory
cargo xtask check-toolchain                          # the pinned channel
cargo xtask package-bundle 0.29.0 --out <dir>        # the current OCI manifest digest
```

`cargo nextest run --workspace --release --locked` is the gate's test step and reports its own totals; the
command above runs the same tests under libtest, which prints what a test prints. The
Release row's repository-controlled claims are checked by
[`xtask/tests/release_workflow.rs`](xtask/tests/release_workflow.rs): the current bundle pin, exact
OCI-layout copy, write-once tag checks, digest-signing and verification order, development status
and protected-main changelog route all fail closed offline. Actual GHCR and Sigstore results remain
release-time observations and are not claimed before an eligible tag runs.

## External dependencies

Substrate has no source dependency on another b10x component. Cross-component compatibility
uses stable wire contracts and conformance fixtures, never sibling implementation-path dependencies.
