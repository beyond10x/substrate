---
format: aep.planning-md/3
id: approval-record:operator-accepts-oci-rootless-adr-2026-11-30
kind: approval-record
status: approved
title: The operator accepts the OCI unpack-and-run-rootless decision with its four defaults
relations:
- decides: architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver
revision: 2
transitions:
- {from: "draft", to: "approved", at: "2026-11-30T13:45:26Z", actor: "human:operator", revision: 2}
---
# The operator accepts the OCI unpack-and-run-rootless decision with its four defaults

On 2026-11-30 the operator answered D7 for
`architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver`: "A, accept
the OCI unpack-and-run-rootless ADR as written with its four defaults".

| question | answer |
|---|---|
| Q1, the private top | A: a tmpfs in the namespace of the run, bounded by `memory.max` |
| Q2, the environment | A: the spec and the config merged by name, the spec winning |
| Q3, a user given by name | A: refused unless the spec names a numeric `user` |
| Q4, the blobs after unpack | A: removed once the tree is published |

The alternatives put beside it were B (`crun` with a runtime bundle, a second mechanism) and C
(Q1 = B, a disk top under the daemon's state). A numbered ADR under `adr/` carries the decision
before any code (invariant 8).
