---
format: aep.planning-md/3
id: story:a-port-reached-only-by-the-runs-it-allows
kind: story
status: draft
title: A declared port of a workload is reached only by the runs its endpoint allows, at an address the daemon reports
summary: 'Endpoint exposure peers: a listener in each peer namespace relayed into the target, nothing on the host, no-egress kept; fact endpoint.peers.'
owner: substrate
relations:
- decomposes: epic:oci-image-runs-rootless-on-the-host-driver
- depends_on: story:inbound-endpoint-for-a-confined-exec
- depends_on: story:host-driver-supervised-workload
- depends_on: story:sdk-drives-workload-routes
- depends_on: story:a-workload-restarts-by-policy-and-ends-with-its-lease
scope:
- confidence: cited
  path: crates/b10x-substrate-sdk/src/lib.rs
- confidence: cited
  path: crates/b10x-substrate-sdk/src/model.rs
- confidence: cited
  path: crates/substrate-daemon/src/app
- confidence: cited
  path: crates/substrate-daemon/tests/runtime_vectors.rs
- confidence: cited
  path: crates/substrate-host/src/egress.rs
- confidence: cited
  path: crates/substrate-host/src/probe.rs
- confidence: cited
  path: crates/substrate-wire/src/lib.rs
- confidence: cited
  path: scripts/delegated-lane.sh
- confidence: cited
  path: scripts/gate.sh
revision: 4
---
# Story: a declared port of a workload is reached only by the runs its endpoint allows, at an address the daemon reports

## Where the requirement comes from

Item 3 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
epic `container-runtime`, outcome 3: "a contract port of a container workload is reachable by the
workloads linked to it and by nothing else", and outcome 5, links). The process listens inside
its own network namespace. A caller on the same node reaches a declared port at an address
Substrate reports, and nothing else does. cloudspec defines the address model (its story
`contract-port-addresses`); the caller maps it onto names, ports and peers. The stakeholder is the
session that maintains `weft`. Decided by
`architecture-decision-record:a-declared-port-is-reachable-only-from-the-runs-it-allows`
(accepted, D8 = A), with `decision-blocker:who-picks-the-address-a-peer-dials` cleared by its
option A: the peer's spec declares at deploy each `{name, port, target}` it dials; the daemon
writes a loopback address for the name into the peer's `/etc/hosts`, puts a listener there, and
relays a connection only while an endpoint of the target lists the peer. Endpoints and workloads
may be made in any order; the ADR's decision 1 is corrected to that answer.

A port is not specific to an OCI image: every case of this story runs on a tar image, and the
story needs no OCI story. Its only path to the OCI work is through
`story:sdk-drives-workload-routes`, whose test uploads with the SDK image client.

## Found

- An endpoint of ADR 0057 binds `127.0.0.1` or a node address on the host, and every process that
  reaches it connects
  (`adr/0057-an-inbound-endpoint-is-a-daemon-relay-into-a-no-egress-run.md:71`, `:109`). Its
  refusals `endpoint.unserved` and `endpoint.exposure-unserved` come before the target checks
  (`:90-94`).
- The egress aperture puts a listener inside the namespace of a run without giving it an
  interface (`crates/substrate-host/src/egress.rs:5-26`), and writes a generated `/etc/hosts` that
  maps each aperture host to its own loopback address, the n-th on `127.0.0.n`, after the header
  lines (`egress.rs:250-267`). A host name mapped twice is refused (`a_host_is_mapped_twice`,
  `egress.rs:280`). The endpoint helper connects inside the target namespace (ADR 0057 decision 3).
- A mount beneath a tree entry of a read-only image view needs its target in the tree, else
  `image.mount-target-absent` (ADR 0055 decision 7; `crates/substrate-host/src/image/view.rs:14-18`):
  that holds for `/etc/hosts` as it does for an aperture's.
- A run has `exec.no-egress` and a `lo`-only `/proc/net/dev` today
  (`crates/substrate-host/src/process.rs:3661-3664`).
- No endpoint code exists yet: `story:inbound-endpoint-for-a-confined-exec` is a draft.

## Outcome

A workload spec may name `dials: [{name, port, target: {workload: <name>}}]`, at most
`MAX_WORKLOAD_DIALS` (8, a proposal the slice holds with a case). Each name is a host name; it
gets the next free loopback address after the apertures' own, and the generated `/etc/hosts` of
the run maps it there. The daemon puts a listener on that address and port inside the peer's
network namespace. The applied record of the peer lists each dial with its `address`, so the
address is known before the peer starts, and the peer and the target deploy in either order.

`POST /v1/endpoints` takes the exposure `peers` and `peers: [{workload: <name>}]`, names of
workloads of the endpoint's subject, as the corrected ADR decision 1 states. A peer need not be
deployed yet: the endpoint is accepted, and the relay for that peer starts once a workload of that
name runs and declares a dial to the endpoint's target and port. A name is resolved in the
endpoint's subject only, so a workload of the same name under another subject is never served.
A connection accepted on a dial's listener is relayed by the helper of ADR 0057 into
`127.0.0.1:<port>` of the target only while an endpoint of that target and port lists the peer;
otherwise it is closed at accept. Nothing listens on the host.
A process of the host, a run that is not a peer, and a peer dialling another port reach nothing.
Both runs keep `exec.no-egress`. The listeners of a workload peer are made again when the peer runs
again. The fact `endpoint.peers` is published only where the mechanism ran once between two
throwaway sandboxes. Without it, the exposure `peers` and a spec naming `dials` are each
`endpoint.exposure-unserved` (501), naming `peers` and `dials`. The SDK builder takes `dials`, the
endpoint call takes the exposure, and `Machine` gains one accessor, `endpoint_peers()`, for the
fact.

## Scope

- `crates/substrate-host/src/egress.rs`: a dial's listener in the peer namespace, its lines in the
  generated `/etc/hosts` and its address after the apertures'; the endpoint module of
  `story:inbound-endpoint-for-a-confined-exec`: the relay of an accepted connection to the target
  helper while an endpoint lists the peer.
- `crates/substrate-host/src/probe.rs`: the fact.
- The workload module of the host crate (`story:host-driver-supervised-workload`): `dials` on the
  spawn and on each relaunch.
- `crates/substrate-daemon/src/app/`: the endpoint operation with `peers`; `dials` on the deploy
  admission; the addresses on the applied record of the peer.
- `crates/substrate-wire/src/lib.rs` and the successor bundle (`xtask/bundle-source/<next>/`,
  `contracts/substrate-wire/<next>/`): `dials` on the workload spec and applied record,
  `MAX_WORKLOAD_DIALS`, the exposure `peers` with peers by workload name, `MAX_ENDPOINT_PEERS`
  (16), `workload.dial-invalid` (422: a name that is not a host name, a name mapped twice by two
  dials or by a dial and an aperture), `endpoint.exposure-unserved` naming `peers` or `dials`, each
  with a vector.
- `crates/b10x-substrate-sdk/src/lib.rs`, `model.rs`: the workload builder of
  `story:sdk-drives-workload-routes` takes `dials`, the endpoint call takes `peers`, and
  `Machine::endpoint_peers()`.
- `crates/substrate-daemon/tests/runtime_vectors.rs`: one function of the delegated lane on a tar
  image that holds an empty `/etc/hosts`; `IMAGE_PROGRAM` (`:9633-9655`) gains `serve <port>`
  (accepts, answers each line with `pong <line>`) and `dial <name> <port> <text>` (reads the address
  of `<name>` from `/etc/hosts` itself, since a static program has no name service, connects, sends
  the text and prints the answer, or `refused` or `closed`).
- `scripts/delegated-lane.sh`: the new required lines. `scripts/gate.sh`: the successor bundle in
  the `check-bundles` list (`:134`).

## Domain relations

No ess/1 document of this repository declares an endpoint, a dial or a peer.

- Endpoint -> target run, many-to-one, by id; the target exists before its endpoint, and the
  endpoint closes when the target is terminal. Decided in accepted ADR 0057, decisions 1 and 4 (no
  code yet).
- Endpoint -> peer workload, many-to-many, by name within the endpoint's subject; the peer may be
  deployed before or after the endpoint. Decided in the accepted ADR, decision 1 as corrected to
  the operator's answer A of 2026-11-30.
- Workload -> dial, one-to-many, at most `MAX_WORKLOAD_DIALS`; a dial names its target workload by
  name, which may not exist yet. Decided by the operator's answer A to
  `decision-blocker:who-picks-the-address-a-peer-dials` (2026-11-30).

## Tests stay fast

The admission rules (bounds, names, the fact) are portable-lane cases and unit cases,
in the gate test step. The real reach is one function of the delegated lane with three workloads
on one tar image: B serves a port, A and C dial it, only A is a peer. The restart cases wait the
first back-off of 1,000 ms. The function starts one daemon and stays under the 60 s per-test bound;
each case is timed before it is added, and the test step stays within its 120 s budget.

## Acceptance

A peer reaches the port at the name it declared, and nothing else reaches it. Each item is red
today: no spec takes `dials`, and no endpoint takes the exposure `peers`.

1. Delegated lane: workload B serves port 8080. Workloads A and C each declare `dials: [{name:
   "b", port: 8080, target: {workload: "B"}}]`; an endpoint of B on 8080 lists A only. The applied
   record of A lists the dial with an `address` on `127.0.0.0/8`, and A's `/etc/hosts` maps `b` to
   it. `dial b 8080 ping` in A prints `pong ping`. In C it prints `closed`, with no byte read. A
   `dial b 8081` in A prints `refused`. On the host, a connect to A's reported address and port 8080
   is refused, and the host's `/proc/net/tcp` lists no listener on it. The runner prints `runtime
   endpoints peers reach: executed`.
2. While the endpoint exists and A's listener is bound, `exec.no-egress` stays `true` for A and B,
   and `/proc/net/dev` of each lists `lo` only.
3. After B is restarted, `dial b 8080 ping` in A prints `pong ping` again. After A runs again by
   policy, its applied record names the same address and the dial succeeds. After the endpoint is
   deleted, the dial in A prints `closed`.
4. Delegated lane, endpoint first: an endpoint of B on 8080 listing peer `D` is created while no
   workload `D` exists, and is accepted. Workload D is then deployed with the dial of item 1, and
   `dial b 8080 ping` in D prints `pong ping`. A workload named `D` of another subject with the
   same dial prints `closed`: names resolve in its own subject, where no endpoint lists it. The
   runner prints `runtime endpoints peers endpoint first: executed`.
5. Admission: delegated lane, a dial on a tar image without `/etc/hosts` is answered
   `image.mount-target-absent` by the driver at dispatch (ADR 0056 decision 10, step 8). Portable
   lane, checked before the fact as ADR 0057 orders its lexical `endpoint.port-invalid`: seventeen
   peers and nine dials are `request.schema-invalid`, and a dial named `b c` and two dials named `b`
   are each `workload.dial-invalid`. Each code is compared with its vector.
6. A unit case of the admission: a snapshot with `endpoint.loopback` and without `endpoint.peers`
   refuses the exposure `peers` and a deploy naming `dials`, each `endpoint.exposure-unserved`
   naming the member, compared with its vector. `Machine::endpoint_peers()` is true on the
   delegated lane and false on the portable lane.
7. `scripts/delegated-lane.sh` requires the lines of items 1 and 4, and `bash scripts/gate.sh`
   exits 0 with the successor bundle in its `check-bundles` list.

## Depends on

`story:inbound-endpoint-for-a-confined-exec` (the endpoint and its helper),
`story:host-driver-supervised-workload` (the workload family), `story:sdk-drives-workload-routes`
(the workload builder and record this story extends), the accepted architecture decision record
and the cleared blocker, carried by a numbered ADR under `adr/` before code (invariant 8).
