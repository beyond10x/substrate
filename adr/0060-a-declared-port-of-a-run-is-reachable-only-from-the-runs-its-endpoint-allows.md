---
status: accepted
date: 2026-11-30
---

# ADR 0060: a declared port of a run is reachable only from the runs its endpoint allows

Decider: the operator, 2026-11-30, relayed by the operator's session (D8, option A);
`approval-record:operator-accepts-peer-ports-adr-2026-11-30`, which also answers
`decision-blocker:who-picks-the-address-a-peer-dials` with its option A. Carries
`architecture-decision-record:a-declared-port-is-reachable-only-from-the-runs-it-allows`. It
extends [ADR 0057](0057-an-inbound-endpoint-is-a-daemon-relay-into-a-no-egress-run.md) with a
third exposure and changes none of its decisions. The design comes before code (invariant 8): this
record adds an exposure, a start member, a capability fact, refusal codes and a successor bundle,
and no code yet.

## Context

- ADR 0057 exposes a port of a confined exec or workload at `127.0.0.1` or a node address (ADR
  0057 decisions 1 and 5). Any process that can reach that address connects: "A `node` endpoint is
  an unauthenticated TCP port" (ADR 0057 § Consequences), and a `loopback` endpoint is open to
  every local process alike.
- ADR 0057 names an endpoint target by id, so the target exists before its endpoint. Two parts
  that link to each other cannot both exist before the other under that rule alone.
- A run gets its view and environment at its start. The daemon cannot add a name to the
  `/etc/hosts` of a running peer, and the environment of a workload is fixed in its spec
  ([ADR 0056](0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md)
  decision 2).
- The egress aperture already puts one listening socket inside the network namespace of a run:
  a helper joins the namespace once, binds, listens and hands the listener out over
  `SCM_RIGHTS`, and the forwarder never enters it (`crates/substrate-host/src/egress.rs:5-26`).
  The endpoint helper of ADR 0057 decision 3 is its mirror: one `connect` to `127.0.0.1:<port>`
  inside the target namespace.
- The `weft` repository runs parts whose contract ports must be reachable by the parts linked to
  them and by nothing else (its epic `container-runtime`, outcome 3). cloudspec defines the
  address model (one network per scope, the address is the label of the part and the port; its
  story `contract-port-addresses`). Substrate takes a list of peers and ports, not those names.

## Decision

1. **An endpoint may have the exposure `peers`.** `POST /v1/endpoints` takes `{target, port,
   exposure: peers, peers: [{workload: <name>}]}`, at most `MAX_ENDPOINT_PEERS` peers (16, a
   proposal). A peer is named by the name of a workload of the endpoint's subject, resolved in that
   subject only, and need not be deployed yet: **endpoints and workloads may be made in any
   order**. The relay for a peer starts once a workload of that name runs and declares a dial to
   the endpoint's target and port (decision 3). The target is named as in ADR 0057 decision 1.
2. **Nothing listens on the host.** For each peer, the daemon puts one listener inside the
   network namespace of that peer, by the helper of the egress aperture. Per accepted
   connection, the helper of ADR 0057 decision 3 connects to `127.0.0.1:<port>` inside the target
   namespace, and a relay in the host namespace copies the bytes. Neither run gets an interface or
   a destination of its own, so `exec.no-egress` stays `true` for both. A process of the host, a
   run that is not a peer, and a peer on another port reach nothing.
3. **The peer declares the address it dials, and Substrate reports it.** The spec of the peer
   declares, at deploy, each `{name, port, target}` it dials. The daemon gives the name a loopback
   address in the `/etc/hosts` of the peer and a listener there, reports the address on the peer's
   applied record, and relays a connection only while an endpoint of the target lists that peer;
   otherwise the connection is closed at accept. The address is known before the peer starts, so
   the caller can put it in the peer's environment or configuration.
4. **Lifetime** follows ADR 0057 decision 4 on the target side. On the peer side, a listener ends
   with the namespace of the peer and is made again in the new namespace when a workload peer is
   launched again. A connection ends with either namespace.
5. **Bounds** are those of ADR 0057 decision 6, counted per endpoint over all its peers.
6. **The fact `endpoint.peers`** is published only after the mechanism ran once between two
   throwaway sandboxes (a connection delivered from one to the other, a connect from the host
   refused, neither namespace with an interface), and is absent otherwise (invariant 3). A start
   naming the exposure without it is `endpoint.exposure-unserved` (501), naming `peers`.
7. **A successor bundle** carries the exposure, the member, the fact and the refusals, each with a
   vector, and rewrites no released byte (invariant 6).

## Alternatives

- *A `loopback` endpoint of ADR 0057 and a filter by peer credentials.* A TCP peer on loopback has
  no credential the daemon can read, so the filter cannot be built.
- *A virtual ethernet pair or a bridge per scope with nftables.* It needs `CAP_NET_ADMIN` and gives
  each run an interface, so `exec.no-egress` could not stay `true` (the reason ADR 0057 refused its
  option B).
- *The endpoint names its peers by id and the daemon reports the address afterwards.* The peer
  must run already and learns the address only by a channel outside Substrate.
- *The caller picks each address from a reserved loopback range (D8 B)* and passes it to the peer
  itself; the daemon refuses an address in use.
- *Not now (D8 C).* Parts reach each other on fixed host loopback ports.

## Consequences

- A helper process enters the namespace of each peer once per listener, and that of the target
  once per connection: the surface of ADR 0057, twice.
- The service sees loopback as the address of its client, as with ADR 0057.
- Default deny is by construction: there is no listener for anything not named.
- A peer that declares a dial to a target with no endpoint listing it gets a listener whose
  connections are closed at accept, until such an endpoint exists.
- **What stays true of the isolation floor.** Neither run gains an interface or a destination;
  `exec.no-egress` holds for both, and the user namespace, the seccomp program and the bounds are
  unchanged.
- `AGENTS.md` invariant 6, the gate section and the lane counts of the runtime vectors move with the
  successor bundle, as with every successor.

## Not decided here

- The address model of cloudspec, which the caller maps onto peers and ports.
- A reach across nodes.
- Authentication on a connection.
- A byte bound or idle timeout.
- The number of the successor bundle.
