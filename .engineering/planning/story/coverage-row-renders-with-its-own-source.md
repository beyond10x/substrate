---
format: aep.planning-md/3
id: story:coverage-row-renders-with-its-own-source
kind: story
status: draft
title: A coverage row renders with the source rule of its own family
summary: The renderer takes the first matching prefix, so image.oci rows name ADR 0055; the longest prefix wins and the next bundle names ADR 0059.
owner: substrate
revision: 1
---
# Story: a coverage row renders with the source rule of its own family

## Found

The bundle renderer takes the first source rule whose prefix matches a coverage row. `image.oci`
rows match the `image.` rule first and render with ADR 0055's source instead of ADR 0059's; the
0.35.0 change had to place its `workload.user-and-stop` rule before `workload.` for the same reason
(found by the implementation of `story:workload-spec-names-its-user-and-stop`). Released bundles
carry the wrong source for `image.oci`.

## Outcome

A coverage row renders with the rule of the longest matching prefix, whatever the order of the
rules, and the next bundle's `image.oci` rows name ADR 0059. Released bundles are not rewritten
(invariant 6).

## Acceptance

1. Xtask unit `the_longest_prefix_rule_wins`: with rules `image.` then `image.oci`, an `image.oci`
   row renders with the second. Red today: it renders with the first.
2. The next successor bundle's `coverage.json` names ADR 0059 for every `image.oci` row.
3. Regression guard: `cargo xtask check-bundles` verifies every released bundle byte for byte
   unchanged.
