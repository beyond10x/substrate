---
format: aep.planning-md/3
id: approval-record:operator-accepts-peer-ports-adr-2026-11-30
kind: approval-record
status: approved
title: The operator accepts peer-only ports, with the peer declaring the address it dials
relations:
- decides: architecture-decision-record:a-declared-port-is-reachable-only-from-the-runs-it-allows
- decides: decision-blocker:who-picks-the-address-a-peer-dials
revision: 2
transitions:
- {from: "draft", to: "approved", at: "2026-11-30T13:46:37Z", actor: "human:operator", revision: 2}
---
# The operator accepts peer-only ports, with the peer declaring the address it dials

On 2026-11-30 the operator answered D8 for
`architecture-decision-record:a-declared-port-is-reachable-only-from-the-runs-it-allows` and
`decision-blocker:who-picks-the-address-a-peer-dials`: "A, accept the port ADR with the blocker
answered as its option A".

- The ADR is accepted as written: the exposure `peers`, a listener inside each peer's network
  namespace, a relay into `127.0.0.1:<port>` of the target, no interface for either run.
- The blocker's answer is its option A: the spec of the peer declares at deploy each
  `{name, port, target}` it dials; the daemon gives the name a loopback address in the peer's
  `/etc/hosts` and a listener there, and relays a connection only while an endpoint of the target
  lists the peer. The address is known before the peer starts; endpoints and workloads may be
  made in any order.

The alternatives put beside it were B (the caller picks each address from a reserved loopback
range) and C (not now; parts reach each other on fixed host loopback ports). A numbered ADR under
`adr/` carries the decision before any code (invariant 8).
