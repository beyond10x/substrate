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
revision: 1
---
# Story: a declared port of a workload is reached only by the runs its endpoint allows, at an address the daemon reports

## Where the requirement comes from

Item 3 of `epic:oci-image-runs-rootless-on-the-host-driver`, from the `weft` repository (its
epic `container-runtime`, outcome 3: "a contract port of a container workload is reachable by the
workloads linked to it and by nothing else", and outcome 5, links). The process listens inside
its own network namespace. A caller on the same node reaches a declared port at an address
Substrate reports, and nothing else does. cloudspec defines the address model (its story
`contract-port-addresses`). This story takes a list of allowed peers and ports, not the names of
cloudspec. The stakeholder is the session that maintains `weft`. Decided by
`architecture-decision-record:a-declared-port-is-reachable-only-from-the-runs-it-allows`, and
stopped by `decision-blocker:who-picks-the-address-a-peer-dials` until its answer is recorded.

## Found

- An endpoint of ADR 0057 binds `127.0.0.1` or a node address on the host, and every process that
  reaches it connects
  (`adr/0057-an-inbound-endpoint-is-a-daemon-relay-into-a-no-egress-run.md:71`, `:109`).
- The egress aperture puts a listener inside the namespace of a run without giving it an
  interface (`crates/substrate-host/src/egress.rs:5-26`); the endpoint helper connects inside the
  target namespace (ADR 0057 decision 3).
- No endpoint code exists yet: `story:inbound-endpoint-for-a-confined-exec` is a draft.

## Outcome

`POST /v1/endpoints` takes the exposure `peers` and a list of peer runs of the same subject. Each
peer reaches the port of the target at the address Substrate reports for that peer. The answer of
the blocker fixes the shape of that address and when it is known. A connection from a peer is
relayed into the target namespace by the helper of ADR 0057. Nothing listens on the host, and a
process of the host, a run that is not a peer, and a peer dialling another port reach nothing.
Both runs keep `exec.no-egress`. The listener of a workload peer is made again when the peer runs
again. The fact `endpoint.peers` is published only where the mechanism ran once between two
throwaway sandboxes. The SDK takes the exposure and reads the reported address.

## Scope

- `crates/substrate-host/src/egress.rs` and the endpoint module of
  `story:inbound-endpoint-for-a-confined-exec`: a listener in a peer namespace, relayed to the
  target helper.
- `crates/substrate-host/src/probe.rs`: the fact.
- `crates/substrate-daemon/src/app/`: the endpoint operation with `peers`; the reported address
  on the endpoint record and on the workload record of each peer.
- `crates/substrate-wire/src/lib.rs` and the successor bundle: the exposure, `peers`,
  `MAX_ENDPOINT_PEERS`, `endpoint.peer-not-found` (404), and `endpoint.exposure-unserved` naming
  `peers`, each with a vector.
- `crates/b10x-substrate-sdk/src/`.
- `crates/substrate-daemon/tests/runtime_vectors.rs`.

## Domain relations

No ess/1 document of this repository declares an endpoint or a peer.

- Endpoint -> target run, many-to-one, by id; the target exists before its endpoint, and the
  endpoint closes when the target is terminal. Decided in accepted ADR 0057, decisions 1 and 4 (no
  code yet).
- Endpoint -> peer run, many-to-many, peers of the same subject only. Who names whom, and whether
  a peer may be named before it exists: requires stakeholder input,
  `decision-blocker:who-picks-the-address-a-peer-dials`.

## Tests stay fast

The admission rules (subject, bound, unknown peer) are cases of the portable lane and unit cases,
in the gate test step. The real reach is one case in its own function of the delegated lane, with
two workloads on the in-memory image of the OCI story: one serves a port, one dials it. The
function starts one daemon and stays under 60 s; the case is timed before it is added.

## Acceptance

A peer named in an endpoint reaches the port at the reported address, and nothing else reaches
it:

1. Delegated lane: workload B serves port 8080 and workload A is its peer. A connects to the
   address Substrate reports for A and exchanges bytes with B. Workload C, which is not a peer,
   reaches nothing at any address, and neither does a process of the host. A dial of A to another
   port of B is refused.
2. In A and in B, `exec.no-egress` stays `true`, and `/proc/net/dev` lists `lo` only.
3. After B is restarted, A reaches it again at the same address. After A runs again by policy, A
   reaches B again. After the endpoint is deleted, A reaches nothing.
4. A peer of another subject and an absent peer are both `endpoint.peer-not-found`. Seventeen
   peers are `request.schema-invalid`. Portable lane: `endpoint.peers` is absent, and the exposure
   is `endpoint.exposure-unserved` naming `peers`. Each is compared with its vector.
5. `bash scripts/gate.sh` exits 0.

## Depends on

`story:inbound-endpoint-for-a-confined-exec`, `story:host-driver-supervised-workload`,
`decision-blocker:who-picks-the-address-a-peer-dials`, and the acceptance of the architecture
decision record.
