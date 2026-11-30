---
format: aep.planning-md/3
id: architecture-decision-record:a-declared-port-is-reachable-only-from-the-runs-it-allows
kind: architecture-decision-record
status: accepted
title: A declared port of a run is reachable only from the runs its endpoint allows
summary: 'Endpoint exposure peers: a listener in each peer network namespace relayed by the ADR 0057 helper into the target; nothing on the host; no-egress kept for both runs.'
owner: substrate
relations:
- decides: story:a-port-reached-only-by-the-runs-it-allows
- informed_by: story:inbound-endpoint-for-a-confined-exec
revision: 2
transitions:
- {from: "proposed", to: "accepted", at: "2026-11-30T13:46:38Z", actor: "human:operator", revision: 2, decided_on: {"recorded":{"approval":1}}}
---
# A declared port of a run is reachable only from the runs its endpoint allows

Status: proposed. A new reach between two confined runs, which no recorded decision covers. It
is put to the operator with a default, and a numbered ADR under `adr/` carries it before code
(invariant 8). It extends ADR 0057 and changes none of its decisions.
`decision-blocker:who-picks-the-address-a-peer-dials` holds the one question it leaves open.

## Context

- ADR 0057 exposes a port of a confined exec or workload at `127.0.0.1` or a node address
  (`adr/0057-an-inbound-endpoint-is-a-daemon-relay-into-a-no-egress-run.md:38`, `:71`). Any
  process that can reach that address connects: "A `node` endpoint is an unauthenticated TCP
  port" (`:109`), and a `loopback` endpoint is open to every local process alike.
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
   exposure: peers, peers: [{workload} | {exec}]}`, at most `MAX_ENDPOINT_PEERS` peers (16, a
   proposal). A peer is a run of the same subject. A peer that is absent, terminal or of another
   subject is `endpoint.peer-not-found` (404), one answer for all three (design 04 § 9). The
   target is named as in ADR 0057 decision 1.
2. **Nothing listens on the host.** For each peer, the daemon puts one listener inside the
   network namespace of that peer, by the helper of the egress aperture. Per accepted
   connection, the helper of ADR 0057 decision 3 connects to `127.0.0.1:<port>` inside the target
   namespace, and a relay in the host namespace copies the bytes. Neither run gets an interface or
   a destination of its own, so `exec.no-egress` stays `true` for both. A process of the host, a
   run that is not a peer, and a peer on another port reach nothing.
3. **The address a peer dials is reported by Substrate.** Its shape and the moment it is known
   are the open question of the blocker. The default there is that the spec of the peer declares,
   at deploy, the name and port it dials. The daemon then gives the name a loopback address in the
   `/etc/hosts` of the peer, and a connection is relayed only while an endpoint of the target lists
   that peer.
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

- A `loopback` endpoint of ADR 0057 and a filter by peer credentials. A TCP peer on loopback has
  no credential the daemon can read, so the filter cannot be built.
- A virtual ethernet pair or a bridge per scope with nftables. It needs `CAP_NET_ADMIN` and gives
  each run an interface, so `exec.no-egress` could not stay `true` (the reason ADR 0057 refused its
  option B).

## Consequences

- A helper process enters the namespace of each peer once per listener, and that of the target
  once per connection: the surface of ADR 0057, twice.
- The service sees loopback as the address of its client, as with ADR 0057.
- Default deny is by construction: there is no listener for anything not named.

## Not decided here

The address model of cloudspec, which the caller maps onto peers and ports; a reach across
nodes; authentication on a connection; a byte bound or idle timeout.
