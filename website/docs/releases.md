---
title: Release notes
description: What changed in the newest Substrate release, generated from CHANGELOG.md.
---

# What changed in the newest release

This page ends with the newest released section of `CHANGELOG.md`, and `cargo xtask check-docs`
fails when the two differ. Earlier releases are in the
[full changelog](https://github.com/beyond10x/substrate/blob/main/CHANGELOG.md). The
[confinement adapters](./concepts/adapters.md) page explains each adapter the notes name.

The newest release is 0.30.0, published on 28 November 2026. The
[status page](./status.md#newest-release) summarizes it.

A release that moves the contract bundle needs its SDK clients upgraded with the daemon. See the
[deployment rules](./guides/deployment.md#rules-that-do-not-change-by-posture).

<!-- Generated from CHANGELOG.md by `cargo xtask docs-releases`. Edit CHANGELOG.md, not the text below. -->

## 0.30.0 (2026-11-28)

### Added in 0.30.0

- Contract bundle `substrate-wire/0.31.0` (ADR 0055), which the daemon and the Rust SDK
  advertise. It adds six routes and keeps the 45 routes of `0.30.0`. It publishes images: a root
  filesystem received as a gzip-compressed tar in chunks, named by the sha256 of its bytes
  (`sha256:` and 64 lower-case hex digits), unpacked once per digest and shared by every subject
  that holds a record of it. The routes are `images.create` (`POST /v1/images`), `images.chunk`
  (`POST /v1/images/{digest}/chunks`), `images.complete` (`POST /v1/images/{digest}/complete`),
  `images.delete` (`DELETE /v1/images/{digest}`), `images.get` and `images.list`, under the
  `exec` scope of a hosted listener. The optional fact `image.archive` states the store's bounds
  (at most `MAX_IMAGE_ARCHIVE_BYTES`, 100 MiB, `MAX_IMAGE_UNPACKED_BYTES`, 1 GiB, and
  `MAX_IMAGE_ENTRIES`, 65,536) and is published only where the open proved the store and a run on
  an image. The exec start and a session start's exec gain the optional `image`, which the
  applied record echoes; the run sees the image's top-level entries read-only in place of the
  host's system paths. The events `image.created` and `image.deleted` name the digest. The
  sixteen refusals of `IMAGE_REFUSALS` are published with a vector each. A start without the new
  member serializes and hashes as on `0.30.0`. `cargo xtask check-bundle 0.31.0` holds each
  bound to its wire constant and each refusal to its row (`xtask/src/bundle/images.rs`).
- The daemon serves images with `--image-store <directory>`, which has no default and is refused
  beside `--driver kubernetes`. Every image mutation is durable before the driver is reached and
  replays by its operation id; a record of another subject is `image.not-found`. A receiving
  record left by a restart, or older than `IMAGE_RECEIVE_TTL_MS` (15 minutes), is removed with
  its bytes. The ledger schema moves to version 3, which adds the `images` table.
- The image store's bounds (ADR 0055, amendment of 2026-11-28): a subject holds at most
  `MAX_IMAGE_RECORDS_PER_SUBJECT` (16) records and a deployment `MAX_IMAGES` (64), and
  `--image-store-bytes` (default 16 GiB) bounds the bytes, a quarter of them per subject. Every
  record is charged on its own, its declared size while it is received and its unpacked bytes
  once available, whether or not another record names the same tree; beyond a bound a create or
  a complete is `image.store-full`, whose answer names no other subject. A delete is
  `image.in-use` only while a run of the deleting subject holds the tree. A tree goes once no
  available record names it and no run holds it; the daemon's sweep removes every other
  published tree when it starts and in each maintenance round, at most 16 a round.
- Contract bundle `substrate-wire/0.30.0` (ADR 0054), which the daemon and the Rust SDK
  advertised before `0.31.0`. It adds no route and keeps the 45 routes of `0.29.0`. It publishes the local
  endpoint: an aperture the operator declares whose destination is a directory of Unix sockets.
  A start selects one by name through `sandbox.aperture` or `sandbox.apertures`. The
  `exec.egress-apertures` fact lists it with destination `local:<port>`, and only after its
  mechanism was proved. Its applied aperture has mechanism `local-endpoint-forwarder`, `listen`
  and `key`, and names no host path. The optional `sandbox.local_endpoint_key` on the exec start
  and on a session start's exec (1 to `MAX_LOCAL_ENDPOINT_KEY_BYTES`, 64, bytes of
  `^[a-z0-9][a-z0-9-]*$`) names the socket; without it the socket is named by the run's id. The
  three refusals `exec.local-endpoints-unserved` (501),
  `exec.local-endpoint-key-without-endpoint` (422) and `exec.local-endpoint-key-in-use` (409)
  are published with a vector each. A start without the new member serializes and hashes as on
  `0.29.0`. `cargo xtask check-bundle 0.30.0` holds each value to its wire constant
  (`xtask/src/bundle/local_endpoints.rs`). The checks of design 37's executable lists now bind
  `0.29.0` and every later bundle.

### Changed in 0.30.0

- The daemon's Unix socket path names a socket that already listens and is mode `0600`: the
  socket is bound, listening and restricted at a staging name in the same directory and then
  renamed onto the path, so a client finds no path or one that accepts a connection. The test
  helpers that start a daemon take a connection that the socket accepts as its readiness, never
  the path's existence (`readiness::unix_socket_accepts` in `test-support/readiness.rs`).
