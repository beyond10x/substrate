---
format: aep.planning-md/3
id: story:contract-reference-links-a-bundle-a-tag-holds
kind: story
status: draft
title: The contract reference links a bundle that a tag holds
summary: The contract reference links tree/0.29.0/contracts/substrate-wire/<bundle>/ for 0.34.0 and 0.35.0, which the 0.29.0 tag does not hold; a docs check reads each such link against its tag.
owner: substrate
revision: 1
---
# Story: the contract reference links a bundle that a tag holds

## Found

`website/docs/reference/contract.md` links the current bundle as
`tree/0.29.0/contracts/substrate-wire/<bundle>/`. The 0.29.0 tag holds no directory for 0.34.0 or
0.35.0, so the link does not open. The 0.34.0 change wrote it this way and the 0.35.0 change
followed it (found by the implementation of `story:workload-spec-names-its-user-and-stop`).

## Outcome

Every link of the contract reference to a bundle directory opens: it names a ref that holds that
directory (the tag of the release that ships the bundle, or `main` while no tag does).

## Acceptance

1. A docs check case reads every GitHub `tree/<ref>/contracts/substrate-wire/<bundle>/` link of the
   built site and fails when `<ref>` is a tag of this repository that does not hold
   `contracts/substrate-wire/<bundle>/` (read with `git ls-tree` against the local tag). Red today:
   the 0.35.0 link under the 0.29.0 tag.
2. `cargo xtask check-docs` exits 0 after the links are corrected.
