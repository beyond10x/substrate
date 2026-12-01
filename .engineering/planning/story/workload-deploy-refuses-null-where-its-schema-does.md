---
format: aep.planning-md/3
id: story:workload-deploy-refuses-null-where-its-schema-does
kind: story
status: draft
title: A workload deploy refuses null where its schema refuses it
summary: The wire crate takes null for lease_ttl and cwd though the deploy schema refuses it, and keeps the null in the request hash.
owner: substrate
revision: 1
---
# Story: a workload deploy refuses null where its schema refuses it

## Found

The wire crate's workload deploy input takes a JSON `null` for `lease_ttl` and `cwd` as if the
member were absent, while the published deploy schema refuses `null` for both
(`crates/substrate-wire/src/workload_types.rs`, the `Option` members without a null check). The
request hash keeps the `null`, so a client that sends `null` and later omits the member gets a
different hash for the same deploy. Found by the adversary review of
`story:workload-spec-names-its-user-and-stop`, which refuses `null` for its own four members.

## Outcome

A deploy with `null` for `lease_ttl` or `cwd` answers 422 `request.schema-invalid`, as the schema
says, in the next successor bundle.

## Acceptance

1. Wire unit `a_null_lease_ttl_or_cwd_is_refused`: both are refused as `request.schema-invalid`.
   Red today: both are taken.
2. Portable lane: each answers 422, compared with its HTTP vector in the next bundle.
3. Regression guard: a deploy that omits both keeps its request hash (a literal computed on main).
