---
format: aep.planning-md/3
id: architecture-decision-record:oci-images-unpack-and-run-rootless-on-the-host-driver
kind: architecture-decision-record
status: accepted
title: The daemon unpacks an OCI image by digest and runs it rootless under the host driver's confinement
summary: 'D5 = A: manifest digest, blobs by digest, layers and whiteouts into one tree, bubblewrap with one mapped id, image config defaults, an overlay top, secret files; reverses ADR 0055 decision 9.'
owner: substrate
relations:
- decides: epic:oci-image-runs-rootless-on-the-host-driver
- decides: story:oci-image-received-as-blobs-by-digest
- decides: story:oci-workload-takes-the-image-config
- decides: story:oci-run-writes-to-a-private-top-removed-at-its-end
- decides: story:per-run-secret-value-at-a-file-path
- decides: story:machine-proves-a-rootless-oci-run
- informed_by: story:docker-image-backed-workload-slice
- informed_by: epic:container-driver-entry
- informed_by: story:container-private-exec-bootstrap
- decides: story:workload-spec-names-its-user-and-stop
revision: 3
transitions:
- {from: "proposed", to: "accepted", at: "2026-11-30T13:45:26Z", actor: "human:operator", revision: 2, decided_on: {"recorded":{"approval":1}}}
---
# The daemon unpacks an OCI image by digest and runs it rootless under the host driver's confinement

Status: proposed. It records the decision of the operator, D5 = A of 2026-11-30, and the answers
its stories need. A numbered ADR under `adr/` (the next free number when it is written) carries it
before any code (invariant 8). The questions at the end take their default where nobody answers.

Correction of 2026-11-30, made after acceptance: decisions 5 and 9 read the mapping from inside
the run, where `--disable-userns` shows the inside id twice; they now read the outside id from
the host-side `/proc/<pid>/uid_map` of a run started with a `--uid` other than the daemon's. The
citation of the `--ro-bind-data` code pointed at a test's comment and now names
`exec_gate.rs:485`. The decision is unchanged.

## Context

- An image is a gzip tar named by the sha256 of its bytes
  (`adr/0055-the-daemon-unpacks-a-root-filesystem-from-a-sha256-named-archive.md:47`), and ADR
  0055 decision 9 keeps OCI images unserved on the host driver (`:184`).
- The view binds the top-level entries of the tree read-only, by descriptor, with nothing
  writable over them (`crates/substrate-host/src/image/view.rs:3-8`). A mount beneath a tree
  entry needs its target in the tree (`:14-18`).
- A workload takes a required `argv`, and the archive carries no default command
  (`adr/0056-a-workload-is-a-confined-run-the-daemon-supervises-on-the-host-driver.md:68`). Its
  confinement is that of an exec (`:130`).
- An exec is already rootless with a single-id mapping: bubblewrap without privilege,
  `--unshare-user --disable-userns` (`crates/substrate-host/src/process.rs:77`) and the ipc, pid,
  net and uts namespaces (`:3661-3664`). No snapshot fact states the mapping
  (`crates/substrate-wire/src/lib.rs:5202-5209`).
- A per-run secret value is a sealed memfd at a descriptor, and "no file the run can see by
  path" (`adr/0058-a-start-carries-a-per-run-secret-value-held-in-memory.md:132`). The driver
  already puts bytes at a view path from a descriptor with `--ro-bind-data` for the exec gate
  helper (`crates/substrate-host/src/exec_gate.rs:485`).
- The `oci` adapter runs an image by digest through Docker or podman, in-process, off the wire
  (`crates/substrate-host/src/confinement/oci.rs:1-2`; ADR 0044 decision 8). The Docker driver
  track of `ROADMAP.md` (`:30`) and `story:docker-image-backed-workload-slice` serve images
  through a container daemon, which design 04 § 1 calls root-equivalent.
- The `weft` repository needs a service part to run from an OCI image by digest under isolation
  `Container`, over the wire only (its epic `container-runtime`).

## Decision

1. **The mechanism is the host driver's bubblewrap, not a second runtime.** An OCI run is
   built by the same `command` as an exec and a workload, so every item of the isolation floor
   (`AGENTS.md` § Safety envelope) holds unchanged: the non-nestable user namespace, the seccomp
   program with the refusals of ADR 0050, the cgroup bounds, the cleared environment, the
   no-egress namespace, the whole-tree kill. `crun` is not added. No Docker or podman daemon, no
   `newuidmap`, no `/etc/subuid` entry and no root step is used or probed.
2. **An OCI image is named by the digest of its manifest**, `sha256:` and 64 lower-case hex
   digits, the descriptor digest of the OCI image specification. The manifest is an OCI image
   manifest or a Docker image manifest version 2 schema 2. An index or a manifest list is refused
   `image.index-unserved` (422): the caller selects the platform.
3. **The bytes arrive as blobs by digest**, through the chunked upload of ADR 0055 decision 2:
   the manifest, its config and each layer, each named by its own sha256 and compared before
   anything is parsed (ADR 0055 decision 3). A blob whose bytes differ is
   `image.digest-mismatch` (422), which states the observed digest; nothing of it stays. The
   complete of the manifest unpacks the image. A read of the manifest digest answers `available`
   (present) or `image.not-found` (absent). The SDK reads an OCI image layout directory and sends
   its blobs; the wire takes blobs only.
4. **The layers are applied in manifest order into one tree per manifest digest**, under every
   unpack rule of ADR 0055 decision 4, plus the whiteouts of the OCI layer specification: a
   `.wh.<name>` entry removes `<name>` of the layers below, `.wh..wh..opq` empties its directory
   of them, and no whiteout entry is stored. Layers are `tar` or `tar+gzip`; another media type is
   `image.layer-media-type-unserved` (422). The bounds of ADR 0055 apply to the image as a whole
   (the compressed bytes summed, the unpacked bytes, the entries), and one image has at most
   `MAX_IMAGE_LAYERS` layers (128, a proposal the slice holds with a case). The tree is shared
   per digest and held per subject, as the tar tree is (ADR 0055, amendment of 2026-11-28).
5. **The run is rootless with one mapped id.** The run sees one uid and one gid: those of the
   config `User` when it is numeric (`uid` or `uid:gid`), else 0, each mapped to the uid and gid
   of the daemon. The mapping is one line of length 1, and the daemon's uid in it is seen only from
   the host: the host-side `/proc/<pid>/uid_map` of the run reads `<inside id> <daemon uid> 1`.
   Inside the run, under `--disable-userns`, `/proc/self/uid_map` reads `<inside id> <inside id> 1`.
   Files of the tree belong to
   the daemon (ADR 0055 keeps no owner), so inside they belong to the mapped id. A spec may name
   `user: {uid, gid}`, which wins. A config `User` that is a name is refused
   `image.user-unresolved` (422) unless the spec names `user` (question Q3).
6. **The config of the image is the default of the workload spec.** `argv` is the config
   `Entrypoint` followed by `Cmd`, and a spec `argv` replaces both; `cwd` is the spec value, else
   `WorkingDir`, else `/`; `env` is merged by name, the spec value winning (question Q2); the stop
   signal is the spec value, else `StopSignal`, else `SIGTERM`, and the spec names a stop grace in
   milliseconds, bounded by a wire constant. An image whose config yields no `argv` and a spec
   with none is `workload.argv-absent` (422). `ExposedPorts`, `Volumes`, `Healthcheck` and `Labels`
   are not read, and the applied record says which members were taken from the config.
7. **The root of an OCI run is an overlay with a private top.** The tree is the read-only lower
   layer and the top is a tmpfs inside the mount namespace of the run (bubblewrap
   `--overlay-src` and `--tmp-overlay /`). The top is charged to the memory cgroup of the run, so
   `memory.max` bounds it, and it is gone when the namespace is: at a stop, an exit, a restart by
   policy and a daemon restart (question Q1). The fixed mounts of ADR 0055 decision 7 come over
   it. The lower layer is passed by path, not by descriptor: the store is owner-private and owned
   by the daemon, so no other uid can replace it. That guarantee is narrower than a bind by
   descriptor, and the record states it.
8. **A per-run secret value may name a file path.** An entry of `secret_values` (ADR 0058) takes
   an optional absolute `path`. The value is put there as a read-only file of mode `0400`, owned
   by the mapped id, from its sealed memfd by `--ro-bind-data`. It exists in the memory of the run
   only, never in a file of the host. A parent that the tree lacks is made on the private top.
   Without the top, a missing parent is `image.mount-target-absent`.
9. **Each capability is a fact published after a throwaway run proved it**, and absent otherwise
   (invariant 3): `image.oci` (an OCI image unpacked and a run read a file of it),
   `image.writable-top` (a run wrote to its top, and the top was gone after the run),
   `exec.secret-files` (a run read a value at its path), and `exec.user-mapping` (the daemon's
   read of the host-side `/proc/<pid>/uid_map` and `gid_map` of a run it started with a `--uid`
   and `--gid` other than its own, each one line of length 1 whose outside id is the daemon's).
   The names are proposals the slices fix.
10. **Each slice is a successor bundle** that rewrites no released byte (invariant 6), with a
    vector for each refusal.

## What it changes, and what it leaves

- **Reversed:** ADR 0055 decision 9, for OCI images (registries, build and push stay unserved).
- **Amended:** ADR 0055 decision 1 (an image is named by the digest of its archive bytes or of
  its OCI manifest) and decision 7 (the view of an OCI run is an overlay); ADR 0056 decision 2 (an
  OCI image supplies the default `argv`, `cwd`, `env`, user and stop signal); ADR 0058 decision 3
  and its consequence on paths (a value may be a file at a declared path in the memory of the run).
- **Unchanged:** ADR 0044 decision 8. No adapter goes on the wire, the `oci` adapter stays the
  in-process adapter it is, and `driver` stays `host`. The Docker driver track and
  `story:docker-image-backed-workload-slice` stay proposed and deferred. They are not this path,
  and this record does not close them.

## Alternatives

- `crun` with a runtime-spec bundle. It is a second mechanism, every floor item would be proved
  again for it, and it is a new host dependency. D5 allowed it; this record does not take it.
- The `oci` adapter on the wire. It needs Docker or podman, which D5 rules out.
- One tree per layer, stacked as overlay lower layers. It saves the disk of shared layers and
  needs a lower list per run and a path per layer. One flattened tree per image is the simpler
  working path.

## Consequences

- A second untrusted parser (the manifest and config JSON, the whiteouts) runs in the daemon
  process, beside the tar reader of ADR 0055, under the same rules.
- The private top costs memory, not disk: a service that writes much to its root runs into
  `memory.max` and is ended by name (`limit`), as any run at its bound.
- The overlay in a user namespace needs a kernel and a bubblewrap that allow it. Where they do not
  (the hosted runner, whose AppArmor gives a user namespace no capability), `image.writable-top`
  is absent and an OCI run is refused by name; the evidence for the real run is the delegated lane
  of a workstation.

## Questions, each with its default

- **Q1, the private top.** A: a tmpfs in the namespace of the run, bounded by `memory.max`
  (default). B: a directory under the state of the daemon, bounded by the writable-storage quota of
  ADR 0020 and removed at the end of the run.
- **Q2, the environment.** A: the spec and the config merged by name, the spec winning (default;
  what Docker and Kubernetes do). B: a spec `env` replaces the config environment whole.
- **Q3, a user given by name.** A: refused unless the spec names a numeric `user` (default). B:
  resolved from `/etc/passwd` and `/etc/group` of the tree, a third untrusted parser.
- **Q4, the blobs after unpack.** A: removed once the tree is published (default). B: kept per
  digest, so a later image that shares a layer sends it again only if it is gone.

## Not decided here

A registry, pull, build or push; an image index; a workload that survives its daemon; an OCI run
when the daemon itself runs in a container (`story:container-private-exec-bootstrap`); the number
of each successor bundle.

