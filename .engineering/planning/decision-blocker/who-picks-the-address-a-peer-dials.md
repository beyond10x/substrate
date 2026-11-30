---
format: aep.planning-md/3
id: decision-blocker:who-picks-the-address-a-peer-dials
kind: decision-blocker
status: cleared
title: Nobody has decided who picks the address a peer dials, nor whether it is known before the peer starts
relations:
- blocks: story:a-port-reached-only-by-the-runs-it-allows
revision: 2
transitions:
- {from: "open", to: "cleared", at: "2026-11-30T13:46:38Z", actor: "human:operator", revision: 2}
---
# Nobody has decided who picks the address a peer dials, nor whether it is known before the peer starts

## The question

When an endpoint lets a run reach a declared port of another run
(`architecture-decision-record:a-declared-port-is-reachable-only-from-the-runs-it-allows`), which
address does the peer dial, who picks it, and is it known before the peer starts, so that the
caller can put it in the environment or the configuration of the peer?

## Found

- A run gets its view and environment at its start. The daemon cannot add a name to the
  `/etc/hosts` of a running peer, and the environment of a workload is fixed in its spec
  (`adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md:68-75`).
- ADR 0057 names an endpoint target by id, so the target exists before its endpoint
  (`adr/0057-an-inbound-endpoint-is-a-daemon-relay-into-a-no-egress-run.md:38`). Two parts that
  link to each other cannot both exist before the other under that rule alone.
- cloudspec is defining the address model in its story `contract-port-addresses`: one network per
  scope, the address is the label of the part and the port number. It is not settled.
- No ess/1 document of this repository declares an endpoint, a peer or a link.

## Options

- **A (default).** The spec of the peer declares at deploy each `{name, port}` it dials and the
  target workload by name. The daemon gives the name a loopback address in the `/etc/hosts` of the
  peer and a listener there, and relays a connection only while an endpoint of the target lists the
  peer; otherwise the connection is closed at accept. The address is known before the peer starts,
  and endpoints and workloads may be made in any order.
- **B.** The endpoint names its peers by id and the daemon reports the address afterwards. The
  peer must run already and learns the address only by a channel outside Substrate.
- **C.** The caller picks each address in the endpoint from a reserved loopback range and passes it
  to the peer itself. The daemon refuses an address in use.

## What it stops

`story:a-port-reached-only-by-the-runs-it-allows`.

## Cleared when

The answer is recorded as an `approval-record`, the architecture decision record states it, and
the story is refined with it before it is proposed.
