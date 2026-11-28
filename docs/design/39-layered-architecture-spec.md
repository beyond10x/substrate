# Design 39: a layered architecture specification of Substrate in ESS

Status: draft, 2026-11-28. D1 is decided (§ 16); the other open questions in § 16 each carry a
recommended default. Written against `main` at `3a4ff6f083`, the images branch
`wave/2026-11-28-images-wire` at `4d9608f97b` (bundle `0.31.0`) and the workload branch
`wave/2026-11-28-workload-driver` at `126adf37f0` (bundle `0.32.0`, a local branch that was not on
the remote when it was read; its working tree held uncommitted changes to `0.32.0` files, so its
counts are those of the commit). The pinned ESS is 0.99.2 (`spec/ess-inputs.yaml`).

It adds no specification source, no code and no bundle. It proposes how the whole of Substrate is
written as one layered ESS specification: the layers and their call direction, the domains, the
components, the mechanical inventory every item is assigned from, how the six existing projections
fold in without breaking their suites and generated types, the checks that hold the specification,
the code and the wire bundles to each other, and the slices that build it. Invariant 8 of
[`AGENTS.md`](../../AGENTS.md) does not apply to this document: it changes no contract or capability.
The bundles stay the wire authority ([design 07](07-specification-and-conformance.md) § 1); the
specification is held to them, never the other way round.

The shape follows the `agenticspec` repository's `spec/` (system `sessionspec`): `system.yaml`
lists the domains, `components.yaml` gives each component the domains it `owns`, the commands it
`accepts`, the events it `publishes` and how it is `reached_by`, and one file per domain lives under
`spec/domains/`.

## 1. Evidence

### 1.1 What was read

| what | where |
|---|---|
| the accepted internal layers: wire, domain, service, driver ports, adapters, composition | [`architecture/overview.md`](../../architecture/overview.md):44-53 |
| one driver per daemon, chosen by `--driver` | `architecture/overview.md`:30 |
| adapters depend on driver ports; a product may compile the daemon crate only to start a child daemon; "future implementation CI must classify every package by layer and reject forbidden dependency edges, including development and build dependencies" | [`architecture/dependency-rules.md`](../../architecture/dependency-rules.md):11, :46-50, :76-77 |
| resource families, volume and endpoint among them | [`architecture/domain-model.md`](../../architecture/domain-model.md):14-17 |
| the six projections, their formats, pins and checks | `spec/*/system.yaml`, `spec/*/ess-inputs.yaml`, [`spec/README.md`](../../spec/README.md), [`spec/coverage.md`](../../spec/coverage.md), `xtask/src/ess.rs` |
| the advertised bundle | `contracts/substrate-wire/0.30.0/` (`operations.json`, `refusals.json`, `hosted-admission.json`, `schemas/event.json`, `schemas/capability.json`, `schemas/*-frame.json`, `schemas/process-stream-item.json`, `schemas/inputs/`) |
| the crate graph | `cargo metadata --format-version 1 --no-deps --offline` |
| the driver port | `pub trait Driver` at `crates/substrate-host/src/lib.rs`:655; its consumers held by `crates/substrate-daemon/tests/driver_port.rs` |
| the daemon's flags | `struct Arguments`, `crates/substrate-daemon/src/main.rs`:263 |
| the refusal codes the daemon counts | `REFUSAL_CODES` and `the_refusal_codes_are_the_wire_constants`, `crates/substrate-daemon/src/app/health.rs`:242, :1558 |
| session transitions published as operation events | `published_transition`, `crates/substrate-store/src/events.rs`:291 |
| peer-credential admission at connection accept | `crates/substrate-daemon/src/runtime.rs`:266-278 |
| the confined start path and the `linux` adapter | `crates/substrate-host/src/process.rs`, `crates/substrate-host/src/confinement/linux.rs`:1-2 |
| workload runs start as an image exec does | `crates/substrate-host/src/workload/mod.rs` doc comment, workload branch |
| secrets | [ADR 0012](../../adr/0012-secret-slots-are-sealed-memfds.md), [ADR 0058](../../adr/0058-a-start-carries-a-per-run-secret-value-held-in-memory.md) |
| ESS 0.99.2 components | `ess` repository, tag `0.99.2`, `crates/specify/ess-domain/src/component.rs` (module documentation, `RawComponentSpec`, `Reach`) |
| ESS composition | same tag, `docs/design/composition-contract-roles.md`, `docs/design/composition-type-conformance.md`, `crates/specify/ess-composition/src/lib.rs` |
| ESS HTTP binding, error wire codes, enum variant wire names, `refs:` | same tag, `docs/design/http-presentation-binding.md`, `docs/design/error-wire-codes.md`, `docs/design/enum-variant-wire-names.md`, `crates/specify/ess-domain/src/refs.rs` |
| the test step's measured time | `story:gate-test-run-has-margin-under-its-bound` (105 s to 115 s on `main`, 2026-11-24; bound by the sum of test times, not by one test) |

### 1.2 Probes

Each probe ran against a copy in a scratch directory with the pinned `ess` 0.99.2. Nothing in the
repository was changed and nothing was committed.

| id | probe | result |
|---|---|---|
| P1 | a system with a command `naming.wire: workspace.file.read-v2`, an error `naming.wire: workspace.path-escape`, an event `naming.wire: workspace.created`, an enum variant `{name: ExecWorkdir, wire: exec.workdir}`, `refs:` on a command and a component (`substrate-wire:operation/workspace.create`, `substrate-layer:5`), two components publishing one event, one domain no component owns | `substrate v1 — 4 file(s), valid`, exit 0. `ess specify compile --format json` carries `components.<name>.refs` and `commands.<name>.refs` |
| P2 | each projection's `format:` raised to `ess/37`, synthesized again | ledger (`ess/15`) and confinement (`ess/32`): suite bytes unchanged. Workspaces and host processes (`ess/25`): suite bytes changed (`spec_digest`, `contract_digest` and added `query_view` steps, same scenario counts 23 and 92). Generated types: only their two header digest lines change |
| P3 | one root reading every projection's domain files under `ess/37`, with one component per domain in place of the projections' own component declarations | `substrate v1 — 11 file(s), valid` |
| P4 | synthesis of the P3 root | whole: 145 scenarios, 62 refusals, 30.98 s. `--component host-processes`: 31.49 s (1.74 s as its own root); `--component confinement`: 27.63 s (8.14 s as its own root) |
| P5 | the `ess/37` suites of P2 against the interpreted reference | workspaces 23 of 23 passed, host processes 113 of 113 passed |
| P6 | the ledger projection moved from `spec/` to `spec/operations/` | suite bytes unchanged: the digest does not depend on the directory |
| P7 | `ess specify validate` and `compile` of the P3 root | 0.026 s and 0.031 s |

P4 is the decisive measurement for § 9: one root that synthesizes everything is three times slower
today and grows with every domain, the shape of the 53-minute test step of the collection's *Tests
stay fast* rule.

## 2. What ESS 0.99.2 can express, and what it cannot

### 2.1 What it holds

From `component.rs` at tag `0.99.2` (module documentation, the table of rules):

- A component has `name`, `owns.domains`, `accepts.commands`, `publishes.events`, `reached_by`
  (`in_process`, the default; `network`; `command_line`), `cli:`, `naming`, `summary`, `settings:`
  (configuration inputs, each a declared type, with `required`, `secret` and `value`) and `refs:`.
- Refused: an undeclared owned domain, accepted command or published event; a command accepted by
  one component while another owns its domain; two owners of one domain; a component that owns,
  accepts and publishes nothing; a `network` component with no command and no view.
- `bindings:` (event → command, with `delivery` and `on_failure`) are the one edge between
  components the model has. `ess specify graph --format json` prints them as edges of kind
  `binding`, beside `grant` (actor → command) and `emission` (command → event), and groups each
  component's members.
- `naming.wire` on a command, an event, an error and an enum variant; a dotted value validates
  (P1). `refs:` (`provider:key`) on commands, outcomes, bindings, components and outcome groups,
  not on events, errors, types, views or entities (`git grep "pub refs: Refs"` in
  `crates/specify/ess-domain/src`).
- A composition (`ess-composition/N`, `ess specify compose`) imports several compiled systems, one
  component each, keyed by system, version and component (`DuplicateServiceIdentity`); a consumer
  `references` an owner's commands, views and types, and `roles` say a component plays another's
  contract (`implements`, `gates`).
- An `ess-http/1` binding gives a command or a view a method and a path, pinned to the
  specification's source digest (`ess specify http compile`).

### 2.2 What it does not hold, and how each is checked instead

| gap | what the design needs | ESS 0.99.2 | instead |
|---|---|---|---|
| G1 | a component belongs to a layer | no construct (`git grep -i layer` finds none in the component model at tag `0.99.2` or `HEAD`) | `refs: ["substrate-layer:<name>"]` on every component (P1), read from `ess specify compile` by `cargo xtask check-architecture` (§ 11); ESS feature request F1 (§ 15) |
| G2 | "a layer calls only layers below it" | no call edge between components except a binding | crate edges from `cargo metadata` and the daemon's composition-root rule, checked in Rust (§ 11, R3 to R5); bindings checked from `ess specify graph` (R14); F1 |
| G3 | every domain has an owner | "a domain no component owns" is deliberately not refused | R13 |
| G4 | every event has exactly one publisher | two publishers of one event are deliberately not refused | R7 |
| G5 | every refusal code names one error | error wire codes may alias (`error-wire-codes.md`) | R8 |
| G6 | a frame type is the frame of one route | no stream or frame construct; a frame is a type (as `ProcessStreamItem` in `spec/host-processes/wire.yaml`) | R10, a table in the check |
| G7 | one model event published under several wire transitions | `naming.wire` is one name | open question D7 |
| G8 | per-component synthesis that does not scale with the system | `--component` on the P3 root takes as long as the whole (P4) | satellites (§ 9); ESS feature request F2 |

## 3. The layers

### 3.1 The order, refined from the code

The starting proposal put the ledger above the resources. The code calls the other way: a resource
handler decodes, validates, then calls the ledger and the driver. `workspace_create` in
`crates/substrate-daemon/src/app/workspaces.rs` calls `decode_mutation`, `validate_workspace_input`
and `refuse_before_dispatch` (which records the refusal in the store) before it dispatches, and
`b10x-substrate-store` depends on `b10x-substrate-wire` alone, so the ledger names no resource
handler. The order below swaps the two and adds the composition root the proposal left out.

| # | layer | rule | units (crate or module) |
|---|---|---|---|
| C | composition | builds every layer and wires the ports; no request calls it | `substrate-daemon` `main.rs`, `runtime.rs`, `tls.rs`, `app.rs`, `app/health.rs` (the ops listener, [ADR 0045](../../adr/0045-operational-health-and-metrics-use-a-separate-listener.md)), the bins `substrate-container-exec` and `substrate-container-profiles` |
| 1 | clients | reach Substrate over the socket (layer 2), or the confinement contract in process (layer 6); never a lower layer otherwise | `b10x-substrate-cli`, `b10x-substrate-sdk`, `b10x-substrate-mcp`, `b10x-substrate-conformance` |
| 2 | contract | decodes and encodes the wire: routes, request envelope, schemas, frames; the bundles are this layer's authority | `contracts/substrate-wire/`, `b10x-substrate-wire` (vocabulary, § 3.3), `app/routes.rs`, `app/responses.rs`, `substrate-contract-check` |
| 3 | admission | decides who may call what: peer uid, hosted identity, static-bearer development listener, scopes, delegated context, session attachment authority | `runtime.rs`:266-278 (peer uid, at accept), `hosted.rs`, `delegation.rs`, the scope column of `operations.json`, the authority part of `app/sessions.rs` |
| 4 | resources | the resource families, their commands, records and transitions | `app/workspaces.rs`, `app/execs.rs`, `app/sessions.rs`, `app/processes.rs`, `app/process_events.rs`, `app/git_roots.rs`, `app/private_paths.rs`; on the branches `app/images.rs`, `app/workloads.rs` |
| 5 | ledger | durable operations, events, leases, reconciliation snapshots, observations; never calls a resource handler or a driver | `b10x-substrate-store`, `app/operations.rs` (pipeline part), `app/events.rs`, `app/metrics.rs`, `backend_ledger.rs` |
| 6 | driver contract | the ports and the contract a backend serves: the `Driver` trait, capability snapshot and facts, confinement contract (families, properties, profiles, admission), and the vocabulary of mounts, network, program lists, limits and secrets | in `b10x-substrate-host`: `lib.rs` (the trait), `backend`, `confinement` (`mod.rs`, `profile.rs`, `facts.rs`), `confinement_types`, `observation`, `output_retention`, `aperture`, `local_endpoint` |
| 7 | backends and mechanisms | the backends that implement the port and the mechanisms they use: bubblewrap, seccomp, Landlock, cgroup v2, network namespaces and relays, `openat2`, SQLite, Git, the Kubernetes client, the executor | the rest of `b10x-substrate-host`, `b10x-substrate-kubernetes`, `b10x-substrate-kubernetes-client`, `b10x-substrate-executor`, `b10x-substrate-guarded`, `b10x-substrate-exec-gate`, the bin `substrate-cgroup-exec`; SQLite inside `b10x-substrate-store` |

`xtask` is gate tooling and in no layer.

### 3.2 Call direction and dependency direction are two rules

At run time a request goes down: 1 → 2 → 3 → 4 → 5 and 4 → 6 → 7. At compile time two edges go
the other way, both on purpose:

- **Backends depend on the port** (`architecture/dependency-rules.md`:11). `b10x-substrate-kubernetes`
  implements `substrate_host::Driver` (`crates/substrate-kubernetes/src/lib.rs`:92), so a layer-7
  crate depends on the crate that holds the layer-6 trait. The call still goes down, through the
  trait.
- **The ledger port is declared by the driver and implemented above it.** `BackendLedger` is a trait
  of `crates/substrate-host/src/backend.rs`; the daemon implements it over the store
  (`backend_ledger.rs`) and hands it to the driver at open. No crate edge goes from the host crate to
  the store.

So the dependency rule is: a unit of layer *n* depends only on units of a layer below it, except
the named crossings of § 11 (R3).

### 3.3 Where the code does not separate the layers

- `b10x-substrate-wire` is depended on by every layer (store, guarded, executor, host, Kubernetes
  driver, daemon, SDK, conformance, xtask) and depends on no workspace crate. It is the shared
  vocabulary of the contract, not a layer above the others. R3 admits an edge to it from anywhere
  and refuses any edge from it.
- Layers 6 and 7 share `b10x-substrate-host`: the trait, the confinement contract and the
  `HostDriver` with its mechanisms. A crate-level check cannot tell them apart. The driver-port rule
  is held inside the daemon by `driver_port.rs`, which reads source text. Open question D4 asks
  whether the ports move to a crate of their own.
- `b10x-substrate-guarded` (layer 7) holds `DriverError`, the port's error type (its README row).
- Layers 2 to 5 share `b10x-substrate-daemon`. `app/operations.rs` holds the operation pipeline and
  the start admission of an exec (`check_exec_lists`, `check_egress_aperture`,
  `check_writable_roots`, `check_read_only_roots` and others), so one module is layer 4 and layer 5.
  `app/service.rs` holds the session transport (layer 3) and the workspace locks (layer 4).
- The CLI (layer 1) depends on the host crate for `confine run`, which opens a confinement adapter
  in process without a daemon (`crates/b10x-substrate-cli/src/lib.rs`:12-13). The confinement
  contract is reached in process by design ([ADR 0044](../../adr/0044-confinement-is-a-contract-family-served-by-declared-adapters.md)),
  so layer 6 is a second entry point for clients.
- The SDK depends on the daemon behind the optional `linked-daemon` feature and calls
  `substrate_daemon::DaemonConfig::minimum` and `substrate_daemon::serve`
  (`crates/b10x-substrate-sdk/src/managed.rs`:427, :438): the case `dependency-rules.md`:46-50
  allows.
- The host crate dev-depends on the CLI (`cargo metadata`; § *Releases* of `AGENTS.md`).
- The Kubernetes driver names two host items outside the port: `substrate_host::seatbelt::SANDBOX_UNAVAILABLE`
  and `substrate_host::probe_lease_clock()` (`grep` over `crates/substrate-kubernetes/src`).

## 4. The driver side by concept

Two axes, each run family against what confinement gives a run.

### 4.1 Run families

| family | confined | started by | wire |
|---|---|---|---|
| exec | yes | `exec.start` | `0.30.0` |
| session | yes; its start carries a whole exec start (the 16 members of `schemas/inputs/exec-start.json` under `exec` of `pipe-session-start.json`) | `session.start` | `0.30.0` |
| workload | yes; "each run is started exactly as an exec on an image is (`ProcessRuntime::start_workload_run`)" (`crates/substrate-host/src/workload/mod.rs`) | `workloads.deploy` | `0.32.0`, workload branch |
| host process | no: `profile: host`, `confinement: none` ([ADR 0036](../../adr/0036-host-processes-are-a-supervised-resource-family.md)); its own cgroup, no bubblewrap | `process.start` | `0.30.0` |

**Every confined family of a daemon goes through one backend.** A daemon runs exactly one driver,
chosen by `--driver` (`architecture/overview.md`:30). On the host driver, exec, session and workload
runs are all started by the one start path of `crates/substrate-host/src/process.rs` (bubblewrap,
seccomp, cgroup v2, network namespace), which is also the `linux` confinement adapter: "the
existing `HostDriver` — bubblewrap, namespaces, cgroup v2, seccomp and `openat2` — behind the
confinement contract" (`crates/substrate-host/src/confinement/linux.rs`:1-2). On the Kubernetes
namespace driver an exec is a Pod, admitted only on the confinement its probe observed
([ADR 0047](../../adr/0047-a-kubernetes-namespace-driver-serves-workspaces-on-pvcs-and-execs-as-pods.md)).
In process, without a daemon, a client opens one of six confinement backends (`local`, `linux`,
`macos`, `systemd`, `oci`, `pod`) through the confinement contract.

### 4.2 What confinement gives a run

| concept | domain (§ 6) | exec | session | workload (`0.32.0`) | host process |
|---|---|---|---|---|---|
| backend that isolates it | `substrate.confinement`, `substrate.machine` | the daemon's driver | the same | host driver only (`workload.supervised` absent on the namespace driver, ADR 0056 decision 1) | none |
| minimum isolation (§ 5: "floor") | `substrate.confinement` | always | always | always | none |
| filesystem view | `substrate.mounts` | `workspace`, `capsule`, `read_only_roots`, `read_only_files`, `writable_roots`, `workdir`, `workspace_access`, `scratch`; `image` from `0.31.0` | the same | `image` and `cwd`; no workspace | the host's |
| network | `substrate.network` | `sandbox.network`, `aperture`, `apertures`, `local_endpoint_key` | the same | `aperture`, `apertures`, local-endpoint key | the host's |
| program allow and deny list | `substrate.program_lists` | `sandbox.exec_subpaths`, `sandbox.exec_denied_paths` | the same (a `pty` session with a list is refused) | none ("No executable list", `workload-sandbox` in `0.32.0` `schemas/common.json`) | none |
| limits | `substrate.limits` | `limits`: `timeout_ms`, `output_bytes`, `processes`, `memory_bytes`, `cpu_millis` | the same | `cpu_millicores`, `memory_bytes`, `processes` | `timeout_ms`, `expires_at`, lease |
| secrets | `substrate.secrets` | `secret_slots` | the same | none on `0.32.0`; ADR 0058 adds `secret_values` | none |

Sources: `contracts/substrate-wire/0.30.0/schemas/inputs/exec-start.json`, `pipe-session-start.json`
and `process-start.json` (`jq '.properties|keys'`), and the workload branch's
`schemas/inputs/workloads-deploy.json` and `schemas/common.json` (`$defs.workload-sandbox`,
`$defs.workload-limits`).

The minimum isolation, as the safety envelope of `AGENTS.md` lists it: `openat2`
beneath/no-link/no-mount I/O, atomic replacement, a cleared and shaped environment, namespace
no-egress, no nested user namespace, the seccomp refusal of block-exchanging `ioctl` requests, pids
and memory+swap bounds with observed CPU, capability snapshots bound to the backend identity,
output draining, timeout, whole-tree kill, exact capsule-byte verification, read-only `/runtime`
beside writable `/workspace`, owner-private durable state and bounded cleanup.

## 5. Names

Three kinds: **wire-visible** (bundle bytes: members, fact names, refusal codes, event transitions;
renaming is a successor bundle and an ADR, invariant 6), **operator-visible** (daemon flags,
published image and binary names, telemetry labels; renaming is a release-noted interface change,
no bundle) and **internal** (crate, module, type or document term; free to rename).

| name | meaning in one line | kind | clearer name (open question D8) |
|---|---|---|---|
| adapter, confinement adapter | one implementation of the in-process confinement contract (`local`, `linux`, `macos`, `systemd`, `oci`, `pod`); the wire never names it ([ADR 0048](../../adr/0048-the-wire-states-what-a-confinement-adapter-proves-never-its-name.md)) | internal (`AdapterName` is generated from `spec/confinement`; `confinement.adapter-unserved` is a source-only code, § 7.4) | confinement backend |
| driver | the one backend a daemon runs (`host` or `kubernetes`) behind the `Driver` trait | wire-visible (`driver` of the capability snapshot), operator-visible (`--driver`) | keep |
| floor, confinement floor | the isolation every confined run gets whatever it asks (§ 4.2) | internal (documents, `confinement/linux.rs`) | minimum isolation |
| family, confinement family | one capability group of the contract, such as `network-egress` | wire-visible (`confinement.family.*`) | keep |
| property | one mechanism-neutral guarantee, such as `whole-tree-kill` | wire-visible (`confinement.*` facts) | keep |
| fact, capability fact | a proved, published capability of this daemon | wire-visible (`capability.json` `facts`) | keep |
| withheld | a fact the open could not prove, with its cause | wire-visible (snapshot `withheld`) | keep |
| exec gate | the static helper a confined run executes last, holding it to its program allow and deny list with Landlock (design 35) | internal crate and binary (`substrate-exec-gate`); operator-visible flag `--exec-gate` and startup code `config.exec-gate-invalid`; the lists themselves are wire-visible (`sandbox.exec_subpaths`, `confinement.exec-subpaths`) | program list helper |
| exec subpaths, exec denied paths | the program allow-list and deny-list | wire-visible | keep on the wire; "program allow-list" and "program deny-list" in prose |
| secret slot | an operator-declared secret file (`--secret-slot NAME=PATH`) a start names; the child gets its bytes as a sealed memfd at a descriptor; the value never crosses the wire (ADR 0012) | wire-visible (`secret_slots`, `secrets.slots`, `exec.secret-slot-*`), operator-visible (`--secret-slot`) | keep on the wire; "operator secret file" in prose |
| secret value | a per-run secret carried on the start, held in memory only (ADR 0058) | wire-visible once its bundle is cut | keep |
| aperture | an operator-declared egress destination a no-egress run reaches through a relay on `127.0.0.n` | wire-visible | keep |
| local endpoint | an aperture relayed to a Unix socket on the host ([ADR 0054](../../adr/0054-a-local-endpoint-is-an-aperture-relayed-to-a-per-run-socket.md)) | wire-visible | keep |
| capsule, execution capsule | verified read-only input bytes mounted at `/runtime` | wire-visible (`capsule`, `capsule.invalid`, the hash domain `b10x.execution-capsule.v1`) | keep |
| scratch | a per-run writable area with a quota | wire-visible | keep |
| writable root, read-only root, read-only file | operator-declared host paths a run may see, writably or not | wire-visible | keep |
| profile | the confinement a start asks for; on a process record always `host` | wire-visible (process record), internal (`ConfinementProfile`) | keep |
| backend ledger | the port through which a driver reserves its object names in the ledger (design 34 § 4) | internal | keep |
| keeper | the Pod that holds a namespace-driver workspace | internal | keep |
| executor | the static binary of the keeper and exec Pods | operator-visible (image `b10x-substrate-executor`) | keep |
| lane (portable, delegated, namespace) | a test environment and the cases that run in it | internal | keep |

## 6. Domains

ESS names `substrate.<name>`; existing ones keep their names. "New" means no specification today;
"planned" means a decided design with no bundle yet, listed so that the first slice of each knows
its home.

| layer | domain | component | status | owns |
|---|---|---|---|---|
| C | `substrate.deployment` | `daemon-composition` | new | listeners, driver choice, state directory, the ops listener (`/livez`, `/readyz`, `/metrics`), maintenance task labels |
| 1 | `substrate.client` | `substrate-cli` | exists (`spec/client`) | the CLI's presentation types, commands and views |
| 1 | `substrate.mcp` | `substrate-mcp` | new | the 17 tools, 7 resources and `substrate-mcp.*` adapter errors |
| 2 | `substrate.api` | `api` | new | the request envelope refusals and the API majors |
| 3 | `substrate.admission` | `admission` | new | subject from peer credentials, scopes, hosted identity, static-bearer development listener, delegated context, session attachment authority |
| 4 | `substrate.workspaces` | `workspaces` | exists (`spec/workspaces`, adoption only) | workspaces, files, trees, Git baseline and changes, adoption |
| 4 | `substrate.execs` | `execs` | new | exec records, output, signals, retirement |
| 4 | `substrate.sessions` | `sessions` | exists (`spec/sessions`, capture only) | sessions, attachment, pipe and `pty` frames, capture |
| 4 | `substrate.host_processes` | `host-processes` | exists (`spec/host-processes`) | host processes, logs, the process stream |
| 4 | `substrate.images` | `images` | new (images branch, [ADR 0055](../../adr/0055-the-daemon-unpacks-a-root-filesystem-from-a-sha256-named-archive.md)) | image archives and their unpacked roots |
| 4 | `substrate.workloads` | `workloads` | new (workload branch, [ADR 0056](../../adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md)) | supervised workloads and their runs |
| 4 | `substrate.volumes` | `volumes` | planned (design 38 gap 6) | volumes kept across runs |
| 5 | `substrate.operations` | `ledger` | exists (`spec/domains/operations.yaml`) | the operation ledger |
| 5 | `substrate.events` | `events` | new | the event log, cursors, retention, the event stream |
| 5 | `substrate.leases` | `leases` | new | lease policy and the lease sweep |
| 5 | `substrate.reconciliation` | `reconciliation` | new | reconciliation snapshots, restart recovery, containment |
| 5 | `substrate.metrics` | `metrics` | new | resource observations and the metrics stream |
| 6 | `substrate.machine` | `machine` | new | the capability snapshot, driver identity, backend ledger port |
| 6 | `substrate.confinement` | `confinement` | exists (`spec/confinement`) | backends, families, properties, profile admission, minimum isolation |
| 6 | `substrate.mounts` | `mounts` | new | the filesystem view: capsule, read-only roots and files, writable roots, working directory, workspace access, subtree |
| 6 | `substrate.network` | `network` | new | network mode, egress apertures, local endpoints; inbound endpoints planned ([ADR 0057](../../adr/0057-an-inbound-endpoint-is-a-daemon-relay-into-a-no-egress-run.md)) |
| 6 | `substrate.program_lists` | `program-lists` | new | the program allow-list and deny-list and their refusals |
| 6 | `substrate.limits` | `limits` | new | run limits, cgroups, scratch and storage quotas, project quota ids |
| 6 | `substrate.secrets` | `secrets` | new | slot names, the delivery rule, the per-run value of ADR 0058 |

Layer 7 has no domain and no ESS component: a mechanism has no command, event or view of its own.
Its units are classified by the check's unit table (§ 11, R2).

### 6.1 `substrate.secrets`

Secrets have no resource family: no route creates, lists or deletes one. The domain owns:

- **slot names**: daemon configuration, `--secret-slot NAME=PATH` (an owner-private file), published
  as the sorted list `secrets.slots` once a probe proved sealing, descriptor isolation across
  bubblewrap and orphan reconciliation (ADR 0012);
- **the delivery rule**: at dispatch, after every admission check, the driver copies the bytes into a
  memfd sealed `F_SEAL_WRITE|F_SEAL_SHRINK|F_SEAL_GROW|F_SEAL_SEAL`, places it at the descriptor the
  start named and closes its own copy; the child reads names and descriptors from
  `SUBSTRATE_SECRET_SLOTS`; no value, path or length is in the request, the ledger, an event, a log
  or an error (ADR 0012; `crates/substrate-host/src/secrets.rs`, `memfd.rs`);
- **the per-run value** of ADR 0058: `secret_values: [{slot, fd, value}]` on an exec start, a session
  start and a workload spec, excluded from the request hash, accepted only on a Unix socket, held in
  memory; its fact `exec.secret-values` and codes `exec.secret-value-name-taken`,
  `exec.secret-values-required`, `exec.secret-values-transport`, `exec.secret-values-unserved` and
  `workload.secret-values-lost` are planned, in no bundle yet;
- **the refusals**: `exec.secret-slots-unserved` and `exec.secret-slot-unknown` (published);
  `exec.secret-slot-descriptor-invalid`, asserted by the runtime vectors
  (`crates/substrate-daemon/tests/runtime_vectors.rs`:3650) and in no bundle; and the source-only
  `exec.secret-slot-unreadable` and `exec.secret-slot-unsealed` (§ 7.4).

Whether a client-facing secret resource is wanted is open question D9.

## 7. Inventory

Every count is recomputed by the command beside it, run from the repository root with
`B=contracts/substrate-wire/0.30.0`. `I` is the images branch, `W` the workload branch's commit.

### 7.1 Counts

| item | `0.30.0` (`main`) | `+ 0.31.0` (`I`) | `+ 0.32.0` (`W`) | command |
|---|---|---|---|---|
| operations | 45 | 51 | 60 | `jq '.operations\|length' $B/operations.json`; for a branch, `git show <ref>:contracts/substrate-wire/<v>/operations.json \| jq …` |
| event transitions | 33 | 35 | 44 | `jq -r '.oneOf[] \| (.properties.transition.enum // [.properties.transition.const])[]' $B/schemas/event.json \| sort -u \| wc -l` |
| capability facts | 65 | 66 | 67 | `jq -r '.properties.facts.properties\|keys[]' $B/schemas/capability.json \| wc -l` |
| named refusals, published | 167 | 183 | 189 | union of (a) every string at a `code` member of any JSON under the bundle matching `error.json`'s `code` pattern, `find $B -name '*.json' \| xargs jq -r '.. \| objects \| select(has("code")) \| .code \| strings' \| grep -E '^[a-z][a-z0-9-]*(\.[a-z][a-z0-9-]*)+$' \| sort -u` (165, 181, 187), and (b) the wire crate's refusal constants by the rule of `the_refusal_codes_are_the_wire_constants` (123, 139, 145); (b) adds `event.stream-capacity` and `metrics.stream-capacity` |
| of which in `refusals.json` | 39 | 39 | 39 | `jq '.refusals\|length' $B/refusals.json` (format `b10x.substrate-session-refusals.v1`: the session codes and `exec.output-unrecorded` only) |
| frame families / kinds | 5 / 22 | 5 / 22 | 5 / 22 | `ls $B/schemas \| grep -E 'frame\|stream-item'`; per file `jq -r '[.. \| objects \| (.properties?.type?.const?, .properties?.kind?.const?, .properties?.frame?.const?) // empty] \| unique \| join(" ")'` |
| daemon flags | 38 | 40 | 40 | fields of `struct Arguments` in `crates/substrate-daemon/src/main.rs`: `awk '/^struct Arguments \{/,/^\}/' … \| grep -cE '^    [a-z_]+: '` |
| CLI commands | 13 | 13 | 13 | `jq '.commands\|length' spec/generated/cli/binding.json` |
| MCP tools / resources | 17 / 7 | 17 / 7 | 17 / 7 | `grep -c '^        tool("' crates/substrate-mcp/src/surface.rs`; `grep -c 'template("' …` plus the one static `substrate://machine` |
| workspace crates | 15 | 15 | 15 | `cargo metadata --format-version 1 --no-deps --offline \| jq '.packages\|length'` (14 under `crates/` and `xtask`) |
| host crate modules | 29 | 30 | 32 | `grep -E '^(pub )?mod [a-z_]+;' crates/substrate-host/src/lib.rs \| sed -E 's/.*mod ([a-z_]+);/\1/' \| sort -u \| wc -l` (`git` counted once; test modules excluded) |
| confinement backends / drivers | 6 / 2 | 6 / 2 | 6 / 2 | `pub mod` entries of `crates/substrate-host/src/confinement/mod.rs` that are adapters; `DriverChoice` in `main.rs`:567 |
| daemon modules | 14 + 6 | 15 + 6 | 16 + 6 | `app.rs` and `lib.rs` `mod` lines without `tests` and `test_unix_socket` |
| store modules | 13 | 14 | 15 | `crates/substrate-store/src/lib.rs` `mod` lines without `tests` |

Not in any bundle, and counted apart:

| item | count | command |
|---|---|---|
| source-only refusal candidates | 186 | code-shaped string literals (`"(workspace\|exec\|session\|…)\.[a-z…]"`) in the daemon, host, store, guarded, Kubernetes and wire sources, minus the published set, facts, events, operation ids, file names and the internal session transitions. A heuristic: it holds some strings that are not refusals, and the exact list needs a source change (§ 7.4) |
| internal session transitions | 10 | `session.accepted`, `.ready`, `.attached`, `.exited`, `.cancelled`, `.lease-expired`, `.unknown`, `.retired`, `.lease-renewed`, `.cleanup-failed` (`crates/substrate-store/src/sessions.rs`:988, `operations.rs`:909-912), published as `operation.unknown`, `operation.failed` or `operation.terminal` by `published_transition` |
| ops listener routes | 3 | `/livez`, `/readyz`, `/metrics` (`crates/substrate-daemon/src/app/health.rs`:1051-1071) |

### 7.2 Operations

Each operation is a command or a view of exactly one domain, whose component accepts or owns it.
Rule: the prefix of the id, except `machine.get` → `machine` and `session.authority.mint` →
`admission`.

| domain | component | operations |
|---|---|---|
| `substrate.workspaces` (15) | `workspaces` | `workspace.create`, `workspace.adopt`, `workspace.get`, `workspace.file.read`, `workspace.file.write`, `workspace.file.delete`, `workspace.destroy`, `workspace.lease.renew`, `workspace.file.read-v2`, `workspace.tree.read-v2`, `workspace.git.baseline-file.read-v2`, `workspace.git.changes.read-v2`, `workspace.file.replace-v2`, `workspace.file.edit-v2`, `workspace.file.patch-v2` |
| `substrate.execs` (6) | `execs` | `exec.start`, `exec.get`, `exec.output.get`, `exec.signal`, `exec.retire`, `exec.lease.renew` |
| `substrate.sessions` (7) | `sessions` | `session.capabilities`, `session.start`, `session.get`, `session.attach`, `session.signal`, `session.retire`, `session.lease.renew` |
| `substrate.admission` (1) | `admission` | `session.authority.mint` |
| `substrate.host_processes` (8) | `host-processes` | `process.start`, `process.list`, `process.get`, `process.stop`, `process.stop-by-owner`, `process.lease.renew`, `process.logs.get`, `process.events` |
| `substrate.operations` (1) | `ledger` | `operation.get` |
| `substrate.events` (2) | `events` | `event.list`, `event.stream` |
| `substrate.reconciliation` (2) | `reconciliation` | `reconciliation.snapshot.create`, `reconciliation.snapshot.get` |
| `substrate.metrics` (2) | `metrics` | `metrics.get`, `metrics.stream` |
| `substrate.machine` (1) | `machine` | `machine.get` |
| `substrate.images` (6, `0.31.0`) | `images` | `images.create`, `images.chunk`, `images.complete`, `images.delete`, `images.get`, `images.list` |
| `substrate.workloads` (9, `0.32.0`) | `workloads` | `workloads.deploy`, `workloads.list`, `workloads.get`, `workloads.stop`, `workloads.start`, `workloads.restart`, `workloads.delete`, `workloads.logs.get`, `workloads.lease.renew` |

Total 60. The scopes of `operations.json` (`observe` 9, `workspaces` 15, `exec` 6, `session` 7,
`process` 8 on `0.30.0`; the images and workload operations are under `exec`) are admission data
of each operation, not domains.

### 7.3 Event transitions

Rule: the `resource_kind` of the `event.json` variant.

| domain | component | transitions |
|---|---|---|
| `substrate.operations` (5) | `ledger` | `operation.accepted`, `.refused`, `.failed`, `.unknown`, `.terminal` |
| `substrate.workspaces` (8) | `workspaces` | `workspace.created`, `.lease-renewed`, `.lease-expiring`, `.lease-expired`, `.file-written`, `.file-deleted`, `.destroyed`, `.cleanup-failed` |
| `substrate.execs` (11) | `execs` | `exec.accepted`, `.running`, `.observed`, `.exited`, `.cancelled`, `.unknown`, `.lease-renewed`, `.lease-expiring`, `.lease-expired`, `.cleanup-failed`, `.retired` |
| `substrate.reconciliation` (2) | `reconciliation` | `snapshot.created`, `snapshot.refused` |
| `substrate.host_processes` (7) | `host-processes` | `process.started`, `.lease-renewed`, `.lease-expired`, `.timed-out`, `.stopped`, `.exited`, `.vanished` |
| `substrate.images` (2) | `images` | `image.created`, `image.deleted` |
| `substrate.workloads` (9) | `workloads` | `workload.deployed`, `.running`, `.stopping`, `.stopped`, `.exited`, `.backoff`, `.failed`, `.lease-expired`, `.deleted` |

Total 44. A session has no transition of its own on the wire (§ 7.1, D7).

### 7.4 Named refusals

Rule, first match wins (the check reads `naming.wire` instead, § 11):

| match | domain |
|---|---|
| `auth.*`, `delegated-context.*`, `session.authority-*`, `daemon.startup-refused` | `admission` |
| `request.*`, `resource.not-found` | `api` |
| `session.*` | `sessions` |
| `operation.*` | `operations` |
| `event.*` | `events` |
| `lease.*` | `leases` |
| `snapshot.*` | `reconciliation` |
| `metrics.*`, `exec.metrics-*` | `metrics` |
| `capsule.*`, `exec.inline-capsule-unserved`, `exec.read-only-*`, `exec.writable-root*`, `exec.workdir-*`, `exec.workspace-access-*`, `exec.workspace-scoped-write-*`, `exec.workspace-subtree-*` | `mounts` |
| `exec.aperture*`, `exec.egress-apertures-*`, `exec.network-*`, `exec.local-endpoint*` | `network` |
| `exec.sandbox-exec-*`, `exec.sandbox-path-*`, `exec.sandbox-place-*`, `exec.sandbox-program-*`, `confinement.exec-denied-paths-*` | `program_lists` |
| `exec.scratch-quota-*` | `limits` |
| `exec.secret-*` | `secrets` |
| `exec.sandbox-unavailable`, `confinement.*` | `confinement` |
| `exec.capability-stale` | `machine` |
| other `exec.*` | `execs` |
| `process.*`, `workspace.*`, `image.*`, `workload.*` | `host_processes`, `workspaces`, `images`, `workloads` |

The 189 published codes by domain:

- `admission` (17): `auth.authority-invalid`, `auth.authority-unavailable`, `auth.credential-absent`,
  `auth.scope-denied`, `daemon.startup-refused`, `delegated-context.absent`,
  `delegated-context.audience-mismatch`, `delegated-context.expired`,
  `delegated-context.grant-conflict`, `delegated-context.malformed`,
  `delegated-context.signature-invalid`, `delegated-context.subject-mismatch`,
  `delegated-context.unknown-key`, `session.authority-absent`, `session.authority-expired`,
  `session.authority-redeemed`, `session.authority-unbound`
- `api` (3): `request.body-limit`, `request.schema-invalid`, `resource.not-found`
- `confinement` (3): `confinement.fact-unserved`, `confinement.family-unserved`,
  `exec.sandbox-unavailable`
- `events` (5): `event.cursor-invalid`, `event.retention-gap`, `event.source-mismatch`,
  `event.stream-backpressure`, `event.stream-capacity`
- `execs` (4): `exec.capacity`, `exec.output-unrecorded`, `exec.signal-unserved`, `exec.spawn-failed`
- `host_processes` (18): `process.argv-invalid`, `process.cwd-invalid`, `process.env-invalid`,
  `process.events-readers-exceeded`, `process.expires-at-invalid`, `process.host-posture-refused`,
  `process.host-subject-mismatch`, `process.host-unserved`, `process.keep-reason-required`,
  `process.lease-invalid`, `process.limit-exceeded`, `process.name-conflict`, `process.not-found`,
  `process.owner-invalid`, `process.profile-required`, `process.profile-unknown`,
  `process.reason-required`, `process.timeout-invalid`
- `images` (16, `0.31.0`): `image.archive-invalid`, `image.archive-limit`, `image.archive-unserved`,
  `image.chunk-out-of-order`, `image.digest-invalid`, `image.digest-mismatch`, `image.entry-refused`,
  `image.env-pwd-unserved`, `image.exec-lists-unserved`, `image.in-use`, `image.limit`,
  `image.mount-target-absent`, `image.not-found`, `image.size-mismatch`, `image.store-full`,
  `image.view-entries-exceeded`
- `leases` (1): `lease.expired`
- `limits` (2): `exec.scratch-quota-limit`, `exec.scratch-quota-unserved`
- `machine` (1): `exec.capability-stale`
- `metrics` (3): `exec.metrics-not-requested`, `exec.metrics-unserved`, `metrics.stream-capacity`
- `mounts` (39): `capsule.invalid`, `exec.inline-capsule-unserved`, `exec.read-only-file-absent`,
  `exec.read-only-file-mount-duplicate`, `exec.read-only-file-mount-overlap`,
  `exec.read-only-file-mount-reserved`, `exec.read-only-file-not-a-file`,
  `exec.read-only-file-path-invalid`, `exec.read-only-file-pin-failed`,
  `exec.read-only-files-exceeded`, `exec.read-only-files-unserved`, `exec.read-only-file-symlink`,
  `exec.read-only-root-absent`, `exec.read-only-root-invalid`,
  `exec.read-only-root-not-a-directory`, `exec.workdir-invalid`, `exec.workdir-missing`,
  `exec.workdir-outside-mounts`, `exec.workdir-unserved`, `exec.workspace-access-invalid`,
  `exec.workspace-scoped-write-unserved`, `exec.workspace-subtree-absent`,
  `exec.workspace-subtree-changed`, `exec.workspace-subtree-not-directory`,
  `exec.workspace-subtree-symlink`, `exec.writable-root-absent`,
  `exec.writable-root-mount-duplicate`, `exec.writable-root-mount-invalid`,
  `exec.writable-root-mount-overlap`, `exec.writable-root-mount-reserved`,
  `exec.writable-root-name-invalid`, `exec.writable-root-not-a-directory`,
  `exec.writable-root-not-git`, `exec.writable-root-not-owned`, `exec.writable-root-own-workspace`,
  `exec.writable-roots-exceeded`, `exec.writable-roots-git-unserved`,
  `exec.writable-roots-host-unserved`, `exec.writable-root-workspace-duplicate`
- `network` (14): `exec.aperture-byte-limit`, `exec.aperture-ceiling-in-request`,
  `exec.aperture-destination-in-request`, `exec.aperture-host-listed-twice`,
  `exec.aperture-listed-twice`, `exec.aperture-mode-mismatch`, `exec.apertures-too-few`,
  `exec.apertures-too-many`, `exec.aperture-undeclared`, `exec.egress-apertures-unserved`,
  `exec.local-endpoint-key-in-use`, `exec.local-endpoint-key-without-endpoint`,
  `exec.local-endpoints-unserved`, `exec.network-unserved`
- `operations` (4): `operation.ledger-capacity`, `operation.request-conflict`,
  `operation.result-limit`, `operation.result-unrecorded`
- `program_lists` (6): `confinement.exec-denied-paths-without-subpaths`,
  `exec.sandbox-exec-subpaths-empty`, `exec.sandbox-exec-subpath-undeclared`,
  `exec.sandbox-path-unrepresentable`, `exec.sandbox-place-unserved`,
  `exec.sandbox-program-unlisted`
- `reconciliation` (2): `snapshot.incomplete`, `snapshot.materialization-limit`
- `secrets` (2): `exec.secret-slots-unserved`, `exec.secret-slot-unknown`
- `sessions` (34): `session.already-attached`, `session.attachment-capacity`,
  `session.base64-invalid`, `session.capture-disallowed`, `session.capture-unserved`,
  `session.confinement-unavailable`, `session.control-rate-exceeded`, `session.driver-refused`,
  `session.frame-invalid`, `session.frame-limit`, `session.input-closed`,
  `session.input-close-unserved`, `session.input-limit`, `session.limit-unserved`,
  `session.not-attachable`, `session.not-pipe`, `session.not-pty`, `session.output-backpressure`,
  `session.output-limit`, `session.pty-ended`, `session.pty-exhausted`, `session.pty-failed`,
  `session.pty-unserved`, `session.read-timeout`, `session.resize-failed`, `session.resize-invalid`,
  `session.sequence-invalid`, `session.signal-invalid`, `session.stdin-missing`,
  `session.timeout-invalid`, `session.unserved`, `session.wait-invalid`, `session.window-invalid`,
  `session.write-failed`
- `workloads` (6, `0.32.0`): `workload.cpu-over-ceiling`, `workload.limit`, `workload.name-taken`,
  `workload.not-found`, `workload.not-stopped`, `workload.unserved`
- `workspaces` (9): `workspace.adopt-unserved`, `workspace.already-exists`, `workspace.capacity`,
  `workspace.driver-failed`, `workspace.git-destination-refused`, `workspace.path-depth`,
  `workspace.path-escape`, `workspace.read-limit`, `workspace.write-limit`

**The published set is not every code the daemon answers.** `workspace_create` answers
`workspace.git-authority-invalid` (`crates/substrate-daemon/src/app/workspaces.rs`), and the runtime
vectors assert `exec.secret-slot-descriptor-invalid`; neither is in a bundle or a wire constant. The
heuristic of § 7.1 finds 186 such candidates, among them 41 `workspace.git-*` strings, 19 `confinement.*` strings of
the in-process contract (`confinement.adapter-unserved`, `confinement.local-refused`, …) and 8
startup `config.*` strings. Open question D6 decides whether
the specification names them now.

### 7.5 Capability facts

Rule: by prefix, with the `exec.*` facts split by concept.

- `confinement` (21): the 19 `confinement.*` facts (10 families, 9 properties), `exec.argv-only`,
  `exec.namespaces`
- `events` (4): `events.pull`, `events.retention-events`, `events.stream`, `events.stream-bounds`
- `execs` (2): `exec.max-current`, `exec.signals`
- `host_processes` (1): `process.host`
- `images` (1, `0.31.0`): `image.archive`
- `leases` (2): `leases.clock-tolerance-ms`, `leases.explicit`
- `limits` (5): `exec.cgroup-kill`, `exec.cgroup-limits`, `exec.output-limit-bytes`,
  `exec.scratch-quota`, `workspace.storage-quota`
- `metrics` (3): `exec.resource-usage`, `metrics.stream`, `metrics.stream-bounds`
- `mounts` (7): `exec.inline-capsule`, `exec.read-only-files`, `exec.read-only-roots`,
  `exec.workdir`, `exec.workspace-scoped-write`, `exec.writable-roots.git`,
  `exec.writable-roots.host`
- `network` (2): `exec.egress-apertures`, `exec.no-egress`
- `operations` (5): `operation.ledger-global-max-bytes`, `operation.ledger-global-max-rows`,
  `operation.ledger-subject-max-bytes`, `operation.ledger-subject-max-rows`,
  `operation.result-max-json-bytes`
- `reconciliation` (1): `snapshot.provenance-events`
- `secrets` (1): `secrets.slots`
- `sessions` (3): `sessions.attachment-bounds`, `sessions.pty`, `sessions.unrecorded`
- `workloads` (1, `0.32.0`): `workload.supervised`
- `workspaces` (8): `workspace.atomic-replace`, `workspace.git`, `workspace.guarded-io`,
  `workspace.list-limit-items`, `workspace.max-current`, `workspace.max-file-bytes`,
  `workspace.openat2-beneath`, `workspace.read-limit-bytes`

Total 67. `confinement.exec-subpaths` and `confinement.exec-denied-paths` stay with the confinement
contract, whose `Fact` enum already holds them (`spec/confinement/confinement.yaml`); their start
members and refusals are `program_lists`'.

### 7.6 Frame families

| family | schema | kinds | domain |
|---|---|---|---|
| pipe channel | `pipe-channel-frame.json` | `stdin`, `close-input`, `signal`, `output`, `truncated`, `exit`, `protocol-error` (7) | `sessions` |
| `pty` channel | `pty-channel-frame.json` | `stdin`, `resize`, `signal`, `output`, `exit`, `protocol-error` (6) | `sessions` |
| process stream | `process-stream-item.json` | `event`, `line`, `gap`, `ended` (4) | `host_processes` |
| event stream | `event-stream-frame.json` | `events`, `gap`, `backpressure`, `failure` (4) | `events` |
| metrics stream | `metrics-stream-frame.json` | `usage` (1) | `metrics` |

### 7.7 Daemon flags

Each flag becomes a `settings:` entry of one component (§ 10, R11).

| domain | flags |
|---|---|
| `deployment` (7) | `--socket`, `--state`, `--driver`, `--deployment`, `--exit-on-stdin-close` (hidden), `--ops-listen`, `--ops-require-fact` |
| `admission` (15) | `--allow-uid`, `--delegated-context-key`, `--require-delegated-context`, `--tcp-listen`, `--tcp-path-prefix`, `--tcp-bearer-file`, `--tcp-subject`, `--tcp-actor`, `--tcp-private-overlay`, `--tcp-development-only`, `--tls-listen`, `--tls-certificate-chain`, `--tls-private-key`, `--hosted-identity-origin`, `--hosted-identity-ca-bundle` |
| `machine` (1) | `--kubernetes-config` |
| `workspaces` (2) | `--workspaces`, `--git-source` |
| `sessions` (1) | `--allow-unrecorded-sessions` |
| `events` (1) | `--event-retention` |
| `confinement` (1) | `--bubblewrap` |
| `mounts` (1) | `--writable-root` |
| `network` (3) | `--egress-aperture`, `--local-endpoint`, `--ca-bundle` |
| `program_lists` (1) | `--exec-gate` |
| `limits` (4) | `--cgroup-root`, `--project-quota-ids`, `--exec-cpu-cores`, `--tmp-bytes` |
| `secrets` (1) | `--secret-slot` |
| `images` (2, images branch) | `--image-store`, `--image-store-bytes` |

Total 40.

### 7.8 CLI commands and MCP surface

All CLI commands belong to `substrate-cli` (layer 1), domain `substrate.client`; the domain each
one presents is in brackets. `confine run` [`confinement`], `events` [`events`], `exec run`,
`exec show` [`execs`], `machine` [`machine`], `metrics` [`metrics`], `operation show`
[`operations`], `session show`, `session signal` [`sessions`], `workspace create`,
`workspace destroy`, `workspace renew`, `workspace show` [`workspaces`]. Total 13.

All MCP tools and resources belong to `substrate-mcp` (layer 1), domain `substrate.mcp`. Tools:
`machine_get`; `workspace_create`, `workspace_get`, `workspace_destroy`, `workspace_file_read`,
`workspace_file_write`, `workspace_file_delete`, `workspace_lease_renew`; `exec_start`, `exec_get`,
`exec_wait`, `exec_output_read`, `exec_signal`, `exec_lease_renew`, `exec_retire`;
`operation_get`; `metrics_get` (17). Resources: `substrate://machine` and six templates (workspace, file
page, exec, exec output, operation, metrics): 7.

### 7.9 Crates

| crate | layer | implements |
|---|---|---|
| `b10x-substrate-cli` | 1 | `substrate-cli` |
| `b10x-substrate-sdk` | 1 | the typed client and the managed daemon; no ESS component (D14) |
| `b10x-substrate-mcp` | 1 | `substrate-mcp` |
| `b10x-substrate-conformance` | 1 | the clean-room runner; no ESS component (D14) |
| `b10x-substrate-wire` | 2 (vocabulary, § 3.3) | the wire types of every domain |
| `substrate-contract-check` | 2 | the offline contract checker; no gate step names it (`grep` of `scripts/` and `.github/workflows/`; `xtask/src/json.rs`:33 says its work moved in process) (D10) |
| `b10x-substrate-daemon` | C, 2, 3, 4, 5 by module (§ 3.1) | `daemon-composition`, `api`, `admission`, the layer-4 components, `ledger`, `events`, `leases`, `reconciliation`, `metrics` |
| `b10x-substrate-store` | 5 | the persistence of `ledger`, `events`, `leases`, `reconciliation` and of the layer-4 records |
| `b10x-substrate-host` | 6 and 7 by module (§ 7.10) | `machine`, `confinement`, `mounts`, `network`, `program-lists`, `limits`, `secrets`; the host driver |
| `b10x-substrate-kubernetes` | 7 | the namespace driver |
| `b10x-substrate-kubernetes-client` | 7 | the bounded Kubernetes API client |
| `b10x-substrate-executor` | 7 | the keeper and exec Pod binary |
| `b10x-substrate-guarded` | 7 | `openat2` file access, `DriverError`, the environment rule |
| `b10x-substrate-exec-gate` | 7 | the program list helper |
| `xtask` | none | the gate |

### 7.10 Host crate modules

Layer 6 (contract): `backend` [`machine`], `confinement` (`mod.rs`, `profile.rs`, `facts.rs`)
[`confinement`], `confinement_types` [`confinement`], `observation` [`execs`], `output_retention`
[`execs`], `aperture` [`network`], `local_endpoint` [`network`]; and in `lib.rs` the `Driver` trait
[`machine`].

Layer 7 (backend and mechanisms): `process` [`confinement`: the confined start path],
`seccomp` [`confinement`], `seatbelt` [`confinement`: the `macos` backend], `private_socket`
[`confinement`], `probe` [`machine`], `unsupported` [`machine`], `egress` [`network`], `exec_gate`
[`program_lists`], `quota` [`limits`], `secrets` [`secrets`], `memfd` [`secrets`],
`read_only_files`, `read_only_roots`, `writable_roots`, `workdir`, `submodules` [`mounts`], `git`,
`git_baselines`, `rename` [`workspaces`], `host_process` [`host_processes`], `pty` [`sessions`],
`image` [`images`]; and in `confinement/` the six backends `local`, `linux`, `macos`, `systemd`,
`oci`, `pod`, with `live` and `stdin` [`confinement`]; and in `lib.rs` `HostDriver`.

On the branches: `image_port` [`images`, layer 6], `run_output` and `workload` [`workloads`,
layer 7]. Total 29 on `main`, 30 and 32 on the branches.

### 7.11 Daemon and store modules

Daemon: `main.rs`, `runtime.rs`, `tls.rs`, `app.rs`, `app/health.rs` [C, `deployment`];
`app/routes.rs`, `app/responses.rs` [2, `api`]; `hosted.rs`, `delegation.rs` [3, `admission`];
`app/service.rs` [3 and 4, § 3.3]; `app/workspaces.rs` [4, `workspaces`]; `app/execs.rs` [4,
`execs`]; `app/sessions.rs` [4, `sessions`; its attachment authority 3, `admission`];
`app/processes.rs`, `app/process_events.rs` [4, `host_processes`]; `app/git_roots.rs`,
`app/private_paths.rs` [4, `mounts`]; `app/operations.rs` [5, `operations`; its start admission 4,
§ 3.3]; `app/events.rs` [5, `events` and `reconciliation`]; `app/metrics.rs` [5, `metrics`];
`backend_ledger.rs` [5, `machine`'s port over the store]. Branches: `app/images.rs`,
`app/workloads.rs` [4].

Store (all layer 5): `operations`, `result_bound` [`operations`]; `events`, `process_events`
[`events`]; `leases` [`leases`]; `snapshots`, `recovery` [`reconciliation`]; `backend` [`machine`];
`schema` [`operations`]; `workspaces`, `execs`, `sessions`, `host_processes` [their layer-4
domains, persisted]. Branches: `images`, `workloads`.

## 8. The six projections today

| root | domain | format | suite | generated | runs against |
|---|---|---|---|---|---|
| `spec/` | `substrate.operations` | `ess/15` | `operations-suite.json` (14) | none | the production `Store` (`crates/substrate-store/tests/ess_operations.rs`) |
| `spec/workspaces/` | `substrate.workspaces` | `ess/25` | `workspaces-suite.json` (18 + 5 authored) | `crates/substrate-wire/src/generated/workspace.rs` | interpreted |
| `spec/host-processes/` | `substrate.host_processes` | `ess/25` | `host-processes-suite.json` (92; 113 with authored) | `crates/substrate-wire/src/generated/host_process.rs` | interpreted |
| `spec/sessions/` | `substrate.sessions` | `ess/15` | none | `crates/substrate-wire/src/generated/capture.rs` | none |
| `spec/confinement/` | `substrate.confinement` | `ess/32` | `confinement-suite.json` (5 + 74 authored) | `crates/substrate-host/src/generated/confinement.rs` | interpreted; adapter lanes run the authored scenarios |
| `spec/client/` | `substrate.client` | `ess/25` | none | `spec/generated/cli` | none |

All six declare `system: substrate`, `version: v1`. Two declare a component named
`substrate-daemon` (`spec/client/system.yaml`, `spec/host-processes/components.yaml`), one
`substrate-host`. Every suite and every generated file records the source digest of its root (P2).

## 9. How the projections fold in

### 9.1 Options

- **A. Satellites and a validate-only architecture root.** The six roots stay where they are, each
  with its own suite, generated types and synthesis. `spec/` becomes the architecture root: its
  `system.yaml` lists every domain, its `components.yaml` declares the layered components, and its
  `ess-inputs.yaml` lists the satellites' domain files beside the new ones (a root reads only files
  beneath it, so the ledger moves into `spec/operations/` first, which keeps its suite bytes, P6).
  The architecture root is validated and compiled, never synthesized: 0.03 s (P7).
- **B. One root, one suite.** Everything in `spec/`, synthesized once or per component. 31 s today
  against about 10 s for the separate roots (P4), growing with each domain; every edit anywhere
  moves every suite's digest.
- **C. A composition of the six.** `ess-composition/N` admits the same system under distinct
  component names. It compares selected surfaces and types; it does not validate one model of all
  domains, so ownership conflicts across roots and unowned domains stay invisible.

Recommended: A (D2).

### 9.2 What A changes in each projection

| projection | change | suite and types |
|---|---|---|
| ledger | moves to `spec/operations/` | bytes unchanged (P6) |
| workspaces | `format: ess/37` | suite and type headers regenerate; interpreted 23 of 23 (P2, P5) |
| host processes | `format: ess/37`; `conversions:` and `bindings:` move out of `components.yaml` into `bindings.yaml`, so the architecture root reads them without the satellite's component | suite and type headers regenerate; interpreted 113 of 113 (P2, P5); whether the file split moves bytes is checked in its slice |
| sessions | `format: ess/37` | type bytes unchanged under `ess/37` in P2's copy (`capture.rs`) |
| confinement | `format: ess/37` | suite bytes unchanged (P2) |
| client | none; its `service_forward` callables name the daemon as one component `substrate-daemon`, which is right from a client's side | none; the architecture root reads `client/client.yaml` only, not `client/system.yaml` |

The satellites keep their component declarations; the architecture root does not read them and
declares its own (§ 10). A satellite is raised to `ess/37` first because the architecture root
reads its files under `ess/37`, and a file should mean the same in both roots. Whether any rule
between `ess/25` and `ess/37` changes the meaning of these particular files was not checked; P2
shows only that the suites' digests and query steps move.

## 10. Components

Excerpts. The shapes of `naming.wire`, dotted wire names, `refs:` on components and commands, two
publishers of one event and an unowned domain validated in P1; the layered `owns`/`accepts` of the
existing domains validated in P3. The rest is unvalidated until its slice.

```yaml
# spec/system.yaml
format: ess/37
system: substrate
version: v1
domains:
  - substrate.deployment
  - substrate.client
  - substrate.mcp
  - substrate.api
  - substrate.admission
  - substrate.workspaces
  - substrate.execs
  - substrate.sessions
  - substrate.host_processes
  - substrate.images
  - substrate.workloads
  - substrate.operations
  - substrate.events
  - substrate.leases
  - substrate.reconciliation
  - substrate.metrics
  - substrate.machine
  - substrate.confinement
  - substrate.mounts
  - substrate.network
  - substrate.program_lists
  - substrate.limits
  - substrate.secrets
```

```yaml
# spec/components.yaml (excerpt)
components:
  - component: daemon-composition
    summary: Builds the daemon from its flags, opens the one driver and serves the ops listener.
    owns: {domains: [substrate.deployment]}
    reached_by: network          # the ops listener's /livez, /readyz and /metrics are views
    settings:
      - {name: socket, type: substrate.deployment.SocketPath, required: true}
      - {name: driver, type: substrate.deployment.DriverChoice}
      # UNMAPPED: the types of the 40 flags; each is read from its clap attribute in main.rs in
      # the flags slice (§ 14, S6), not here.
    refs: ["substrate-layer:composition"]

  - component: substrate-cli
    owns: {domains: [substrate.client]}
    accepts:
      commands: [substrate.client.CreateWorkspace, substrate.client.RenewWorkspaceLease,
                 substrate.client.DestroyWorkspace, substrate.client.RunExec,
                 substrate.client.SignalSession]
    refs: ["substrate-layer:clients"]

  - component: admission
    owns: {domains: [substrate.admission]}
    accepts: {commands: [substrate.admission.MintAttachmentAuthority]}   # session.authority.mint
    reached_by: network
    settings:
      - {name: allow-uid, type: substrate.admission.Uids, required: true}
    refs: ["substrate-layer:admission"]

  - component: workspaces
    owns: {domains: [substrate.workspaces]}
    accepts: {commands: [substrate.workspaces.Create, substrate.workspaces.Adopt,
                         substrate.workspaces.Destroy]}
    publishes: {events: [substrate.workspaces.WorkspaceCreated]}
    reached_by: network
    refs: ["substrate-layer:resources"]

  - component: host-processes
    owns: {domains: [substrate.host_processes]}
    accepts: {commands: [substrate.host_processes.StartProcess, substrate.host_processes.StopProcess]}
    # … the 14 commands and 10 events of spec/host-processes/components.yaml
    reached_by: network
    refs: ["substrate-layer:resources"]

  - component: ledger
    owns: {domains: [substrate.operations]}
    accepts: {commands: [substrate.operations.Reserve, substrate.operations.MarkDispatchUnknown,
                         substrate.operations.CompleteSuccess, substrate.operations.CompleteError]}
    publishes: {events: [substrate.operations.Accepted, substrate.operations.Unknown,
                         substrate.operations.Terminal, substrate.operations.Failed]}
    # UNMAPPED: operation.refused. coverage.md records that ESS 0.50.0 refused a disconnected
    # Refused creation state; whether 0.99.2 admits it is re-probed in the ledger slice.
    reached_by: network          # operation.get is a view
    refs: ["substrate-layer:ledger"]

  - component: confinement
    owns: {domains: [substrate.confinement]}
    accepts: {commands: [substrate.confinement.OpenAdapter, substrate.confinement.AdmitProfile]}
    publishes: {events: [substrate.confinement.AdapterOpened, substrate.confinement.ProfileAdmitted]}
    # in_process: a client reaches it through substrate_host::confinement (confine run)
    refs: ["substrate-layer:driver-contract"]

  - component: secrets
    owns: {domains: [substrate.secrets]}
    settings:
      - {name: secret-slot, type: substrate.secrets.SlotDeclarations}
    refs: ["substrate-layer:driver-contract"]
```

```yaml
# spec/domains/secrets.yaml (excerpt)
domain: substrate.secrets
summary: Operator-declared secret files a start names, delivered as sealed memfds; never on the wire.
types:
  - name: substrate.secrets.SlotName
    kind: newtype
    of: String
    # UNMAPPED: the slot name alphabet and bound; read from parse_secret_slot and valid_secret_slot_name in
    # crates/substrate-daemon/src/main.rs and crates/substrate-wire/src/lib.rs in the secrets slice.
errors:
  - name: substrate.secrets.SlotsUnserved
    naming: {wire: exec.secret-slots-unserved}
    fields: [{name: slot, type: substrate.secrets.SlotName}]
  - name: substrate.secrets.SlotUnknown
    naming: {wire: exec.secret-slot-unknown}
    fields: [{name: slot, type: substrate.secrets.SlotName}]
```

```yaml
# spec/domains/machine.yaml (excerpt): one Fact enum per owning domain
domain: substrate.machine
types:
  - name: substrate.machine.DriverKind
    kind: enum
    variants: [host, kubernetes]
```

```yaml
# a resource domain's fact enum, e.g. spec/domains/mounts.yaml (excerpt)
types:
  - name: substrate.mounts.Fact
    kind: enum
    variants:
      - {name: ReadOnlyRoots, wire: exec.read-only-roots}
      - {name: ReadOnlyFiles, wire: exec.read-only-files}
      - {name: Workdir, wire: exec.workdir}
```

A layer-4 command carries its operation id as `naming.wire`, which P1 showed accepts the dotted
form:

```yaml
commands:
  - name: substrate.execs.Start
    naming: {wire: exec.start}
    # UNMAPPED: the input, outcomes and lifecycle of an exec; read from ExecStartInput,
    # ExecState and the exec handlers in the execs slice.
```

Until a resource is modelled with commands, its component lists its operation ids as
`refs: ["substrate-wire:operation/<id>"]` (P1), so the inventory check (R6) holds from the first
slice.

## 11. Cross-layer rules and how each is checked

`cargo xtask check-architecture` is a new verb in the static phase of `scripts/gate.sh`, after
`check-ess`. Its inputs are one `ess specify compile --path spec --format json` (0.03 s, P7), one
`ess specify graph --path spec --format json`, one `cargo metadata --format-version 1 --no-deps
--offline`, the JSON of every bundle from `0.30.0` on, and two source files read as text. It is Rust,
like every other verb.

| rule | held by |
|---|---|
| R1 every ESS component names exactly one layer (`refs: ["substrate-layer:<name>"]`), from the closed set of § 3.1 | `check-architecture` |
| R2 every workspace package, every daemon file and every host-crate module is in the check's unit table with exactly one layer; a package or module not in the table fails | `check-architecture` (a `const` table, as `PAGES` is for `check-docs`) |
| R3 every dependency edge (normal, dev and build, every target) goes from a layer to a lower one, to `b10x-substrate-wire`, or is one of the named crossings: backend → port (`b10x-substrate-kubernetes` → `b10x-substrate-host`), `b10x-substrate-cli` → `b10x-substrate-host` (confinement contract), `b10x-substrate-sdk` → `b10x-substrate-daemon` (`linked-daemon`), `b10x-substrate-host` → `b10x-substrate-cli` (dev, D5); `b10x-substrate-wire` depends on no workspace crate | `check-architecture`; the collection's "classify every package by layer" (`dependency-rules.md`:76-77) |
| R4 outside the composition root, the daemon names nothing of `substrate_host` but the port and what its signature forces | `crates/substrate-daemon/tests/driver_port.rs` (exists; stays in the test step, it reads files) |
| R5 invariants 1 and 2: no Flux crate, no `beyond10x` Git dependency | `cargo xtask check-packages` (exists) |
| R6 every operation id of every bundle from `0.30.0` on is the `naming.wire` of exactly one command or view, or one `substrate-wire:operation/<id>` ref of exactly one component, in a domain owned by a component of layer 3 to 6 | `check-architecture` |
| R7 every event transition is the `naming.wire` of exactly one event, and exactly one component publishes it (G4); host processes through a mapping table until D7 is decided | `check-architecture` |
| R8 every published refusal code (§ 7.1) is the `naming.wire` of exactly one error (G5); a source-only code is reported, not failed, until D6 is decided | `check-architecture` |
| R9 the wire spellings of all `<domain>.Fact` enums are the facts of `capability.json`, each once | `check-architecture` |
| R10 every frame schema of § 7.6 is the frame type of one domain | `check-architecture`, a table |
| R11 every field of `struct Arguments` is a `settings:` entry of exactly one component | `check-architecture`, text of `crates/substrate-daemon/src/main.rs` (the rule `the_refusal_codes_are_the_wire_constants` already reads source the same way) |
| R12 every CLI command is a callable of the binding and its command carries a `substrate-wire:operation/<id>` ref or names a view of a domain that owns that operation | `check-ess` (binding, exists) and `check-architecture` |
| R13 every domain of the architecture root has exactly one owner (G3); two owners and undeclared names are ESS's own refusals | ESS (`validate`) and `check-architecture` |
| R14 a binding invokes a command of the same or a lower layer than the component that publishes its event | `check-architecture` from `ess specify graph` (8 bindings today, all inside `substrate.host_processes`) |

**The bundles stay the contract.** R6 to R10 run from the bundle to the specification: a new
operation, event, code or fact in a successor bundle fails the gate until the specification names
it, and a name the specification gives that no bundle holds fails too, unless it is marked planned
(`refs: ["substrate-wire:planned/<id>"]`). Frozen bundles `0.1.0` to `0.29.0` are not mapped.

## 12. Conformance per domain

| domain | conformance | why |
|---|---|---|
| `operations` | real implementation: the production `Store` (exists) | the store is the implementation |
| `workspaces`, `host_processes`, `confinement` | interpreted reference (exists); confinement's authored scenarios also run in each backend's lane | model checks; the daemon and lanes carry runtime claims |
| `images`, `workloads` | interpreted first, in their own satellites; a production adapter over their store tables like `ess_operations` once measured | the consumer's first gaps (design 38) |
| `execs`, `sessions`, `leases`, `reconciliation`, `events` | interpreted once modelled, each a satellite | lifecycles with commands |
| `admission`, `api`, `machine`, `mounts`, `network`, `program_lists`, `limits`, `secrets`, `metrics`, `deployment`, `mcp` | none: types, errors, facts and settings held to the bundle and the code by R6 to R11 | no lifecycle of their own; their refusals are answered inside a resource's start |
| `client` | none (exists); the CLI's own tests run against the shipped daemon | presentation |

The runtime vectors, the portable and delegated lanes, the quota, chart and namespace lanes and the
bundle checks stay required. No suite here replaces them.

## 13. What stays out

- Product policy, agent loops, fleet scheduling ([`spec/coverage.md`](../../spec/coverage.md)).
- The kernel's enforcement (what bubblewrap, seccomp, Landlock and cgroups actually stop): a model
  cannot observe it; the delegated lane does.
- Schema shapes and byte layouts: the bundle is their authority, and R6 to R10 match names, not
  shapes.
- Clocks: lease expiry, deadlines and retention instants (as in `spec/host-processes`).
- The Kubernetes objects of the namespace driver: held by `namespace-lane check` goldens.
- Release workflows, lanes and the website.
- Layer 7 as ESS components: mechanisms have no commands or events.

## 14. Migration

Each slice is one pull request that is green on its own. The test step ran 105 s to 115 s of its
120 s on `main` (`story:gate-test-run-has-margin-under-its-bound`) and is bound by the sum of test
times over 12 threads, so a slice that adds tests adds their sum divided by 12. No slice adds an ESS
call, a cargo call or a daemon start to a test: `check-ess` and `check-architecture` run in the
static phase.

| slice | change | test step | static phase |
|---|---|---|---|
| S0 | this document | none (planning-only) | none |
| S1 | `check-architecture` with R2 and R3 only: the unit table and the crate edges with the named crossings | pure unit tests over an in-memory metadata fixture, no `cargo` started; timed in the slice, expected milliseconds | `cargo metadata --offline`, well under 1 s |
| S2 | ledger projection to `spec/operations/`; `check-ess` paths | none | unchanged (P6) |
| S3 | workspaces, host processes, sessions and confinement satellites to `ess/37`; suites and type headers regenerated; host-processes bindings into `bindings.yaml` | none | unchanged calls |
| S4 | `spec/` becomes the architecture root (validate and compile only, no synthesis) with the components of § 10 and R1, R13 | none | about 0.03 s (P7) |
| S5 | the new type-only domains: errors with `naming.wire` for all 189 codes, events for all 44 transitions, `Fact` enums for all 67 facts, operation refs on components; R6 to R10 | unit tests of the matchers, in-memory | validate grows with declarations; measured in the slice |
| S6 | `settings:` for the 40 flags; R11 | none | negligible |
| S7 | `images` and `workloads` modelled as satellites with interpreted suites, once their branches merge | none | one synthesis each, timed before and after (the collection's rule for a new generator dependency) |
| S8 | `execs`, `sessions`, `leases`, `reconciliation`, `events` modelled, one slice each | none | one synthesis each, timed |
| S9 | module-level layering of the daemon and host crates, if D4 says so | none | negligible |

Goal first: the consumer waiting on this repository today is the long-lived-service work of design
38, so S7 is ordered before S8.

## 15. ESS feature requests

**F1. Components declare a layer and the components they call.**

> A system needs to state its layering and have `ess specify validate` hold it. Today a component
> has `owns`, `accepts`, `publishes`, `reached_by`, `settings` and `refs`, and the only edge between
> components is a binding (`crates/specify/ess-domain/src/component.rs`, tag `0.99.2`). Proposed,
> under a new `ess/N`: `layers:` in `system.yaml`, an ordered list of names from top to bottom;
> `layer: <name>` on a component; and `calls: {components: [...]}` on a component, the components
> whose commands or views it invokes in process. Refused: a layer listed twice; a component without
> a layer when `layers:` is declared; a `calls` entry naming an undeclared component; a call or a
> binding from a component to one of a higher layer, unless the edge is listed under
> `allowed_upward:` on the calling component with a `refs:` entry that explains it. `ess specify
> graph` prints `calls` edges. Also asked: an opt-in that refuses an unowned domain and a second
> publisher of one event (`ownership: strict` in `system.yaml`).

**F2. Per-component synthesis that does not scale with the whole system.**

> On 0.99.2 a 145-scenario system of six domains synthesizes in 30.98 s; `--component
> host-processes` takes 31.49 s although that component, as its own system, takes 1.74 s, and
> `--component confinement` 27.63 s against 8.14 s. A component's synthesis should cost what its
> operations cost. Reproduction: the six `spec/` roots of `beyond10x/substrate` at `3a4ff6f083`
> read by one `ess-inputs.yaml`.

## 16. Open questions

Each has a default, the option this document recommends.

- **D1. Layer order.** A: C, clients, contract, admission, resources, ledger, driver contract,
  backends and mechanisms, as § 3.1. B: the starting order, ledger above resources (the code calls
  the other way, § 3.1). C: one "service" layer for admission, resources and ledger, as
  `architecture/overview.md`. **Decided A** by the owner, 2026-11-28 ("d1A").
- **D2. Folding.** A: satellites and a validate-only architecture root (§ 9). B: one root, one
  suite. C: a composition. **Default A.**
- **D3. Encoding the layer until F1 exists.** A: `refs: ["substrate-layer:<name>"]` on each component.
  B: a table in `xtask` only. C: wait for F1. **Default A.**
- **D4. Where the ports live.** A: they stay in `b10x-substrate-host`; the check classifies its
  modules by a table. B: a new crate holds the `Driver` trait, its vocabulary, `DriverError` and the
  confinement contract types, so R3 separates layers 6 and 7 by crate (an architecture change, for
  the operator). C: no module-level rule. **Default A.**
- **D5. The host crate's dev-dependency on the CLI.** A: a named crossing of R3. B: a violation;
  the host tests that need the CLI move to the CLI crate. **Default A.**
- **D6. Unpublished refusal codes.** A: the specification names the 189 published codes now; the
  check reports the source-only ones, and each reaches the specification with the successor bundle
  that publishes it. B: name the source-only codes now as well, marked unpublished. C: published
  codes only, no report. **Default A.**
- **D7. Events the model and the wire name differently.** The 10 internal session transitions are
  published as `operation.*` (§ 7.1), and host processes publish 7 wire transitions from 10 model
  events selected by `ended_by` (`spec/host-processes/components.yaml`:38-54). A: a mapping table in
  the check for both. B: thin wire-named events emitted beside the model events. C: an ESS request
  for one event published under several wire names selected by a payload field. **Default A.**
- **D8. Clearer names** (§ 5).
  - D8a "adapter": A: "confinement backend" in documents and new specification names, code renamed
    by a later story. B: keep. C: "sandbox backend". **Default A.**
  - D8b "floor": A: "minimum isolation". B: "baseline isolation". C: keep. **Default A.**
  - D8c "exec gate": A: "program list helper" in documents; crate, binary and `--exec-gate` renamed
    by a later story that keeps the old flag as an alias for one release. B: rename all now. C:
    keep. **Default A.**
  - D8d "secret slot": A: keep the wire name; documents say "operator secret file". B: a new wire
    name in a successor bundle with an ADR. C: keep, no document term. **Default A.**
- **D9. A client-facing secret resource.** A: no; a value never crosses the wire except ADR 0058's
  per-run value on a start. B: a secret resource family whose values cross the wire. C: decide after
  ADR 0058's slice ships. **Default A.**
- **D10. `substrate-contract-check`.** A: classify it as layer-2 tooling and leave it. B: a story to
  retire it, since no gate step names it. **Default A.**
- **D11. Formats.** A: raise the four older satellites to `ess/37` before the architecture root
  reads them (S3). B: keep their formats and accept that the architecture root reads their files
  under other precedence rules. **Default A.**
- **D12. Daemon flags in the specification.** A: `settings:` on components, R11. B: leave flags
  out. **Default A.**
- **D13. Unmodelled resources' operations.** A: operation refs on the component until the
  resource is modelled (§ 10). B: model every resource's commands before R6 is turned on. **Default
  A.**
- **D14. SDK and conformance runner.** A: units of layer 1 in the check's table, no ESS component
  (a component that owns, accepts and publishes nothing is refused). B: a domain each.
  **Default A.**

## 17. Unknown or not read

- The types of the 40 flags, the secret slot alphabet, and the inputs and outcomes of every new
  command: marked `UNMAPPED:` in § 10, read in their slices.
- Whether 0.99.2 admits the ledger's `Refused` creation state (`spec/coverage.md` § *Compiler
  finding* records 0.50.0's refusal).
- Whether moving the host-processes bindings into their own file changes its suite bytes (P6 shows
  the directory does not; a file split was not probed).
- Whether `validate` of the architecture root stays well under a second with all declarations of
  S5: P7 measured 11 files.
- The exact list of source-only refusal codes: § 7.1's count is a heuristic.
- Whether the namespace driver serves sessions: not read; its facts decide at run time.
- The time of `ess_operations` in the test step and of a production adapter for images or
  workloads.
- The workload branch's uncommitted changes to its `0.32.0` files.
