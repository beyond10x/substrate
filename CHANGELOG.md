# Changelog

All notable changes to Substrate are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Contract bundle `substrate-wire/0.35.0` (ADR 0059 decisions 5 and 6), which the daemon and the
  Rust SDK advertise. It adds no route and keeps the 60 routes of `0.34.0`. A deploy may name
  `user: {uid, gid}`, each 0 to `MAX_WORKLOAD_USER_ID` (2147483647): every run of the workload
  then sees that one uid and gid, mapped to the daemon's own in one line of length 1. A deploy may
  name `stop: {signal, grace_ms}`, each optional: the signal is one of `SIGTERM` (the default),
  `SIGINT`, `SIGQUIT`, `SIGHUP`, `SIGUSR1` and `SIGUSR2`, the grace 0 to
  `MAX_WORKLOAD_STOP_GRACE_MS` (300000) ms, `WORKLOAD_STOP_GRACE_MS` (10000) by default. Every stop
  of the workload (the stop route, the restart route, a lease expiry, the stop of a policy
  restart's run that a stop overtook) delivers the signal to every member of the run's cgroup but
  the bubblewrap leader, waits the grace, then kills the cgroup with `cgroup.kill`. The applied
  record states the user and the stop, the defaults included. A user id, a grace or a signal out
  of its range is `request.schema-invalid` (422), each with a vector. A deploy without `user` and
  `stop` hashes as on `0.34.0`. `cargo xtask check-bundle 0.35.0` holds the bounds, the six
  signals and the vectors to the wire crate (`xtask/src/bundle/workloads.rs`).
- The Rust SDK: `WorkloadBuilder::user`, `::stop_signal` and `::stop_grace`.
- Contract bundle `substrate-wire/0.34.0` (ADR 0056, restart by policy and the lease). It adds two
  routes and keeps the 58 routes of `0.33.0`:
  `workloads.restart` (`POST /v1/workloads/{workload_id}/restart`) stops the workload's run and
  starts a new one under one operation, and a stop that fails starts nothing;
  `workloads.lease.renew` (`POST /v1/workloads/{workload_id}/lease/renew`, `{ttl_ms}`) moves the
  lease's end. `restart` takes `never`, `on-failure` (any end but exit status 0, a signal or a
  limit included) and `always`; after an end the run waits a back-off of 1000 ms doubling to
  60000 ms, reset by a run of `WORKLOAD_STABLE_MS` (30000), and the
  `MAX_WORKLOAD_CONSECUTIVE_RESTARTS` (100)th consecutive end leaves the workload `failed`. A
  restart by policy is no operation: it writes the state `backoff`, the events `workload.backoff`
  and `workload.running` and counts `restarts`, and writes no ledger row. A deploy may name
  `lease_ttl` (1000 to 86400000 ms); unrenewed, the daemon stops the workload as an operation of
  its own actor, durable before the stop, with the cause `lease-expired` and the event
  `workload.lease-expired`, and keeps the record. A start or a restart takes a new lease of
  `lease_ttl`; a lease that ended while no daemon ran ends the workload instead of its relaunch.
  A renewal of a workload without a live lease is
  `lease.expired` (409); a restart or renewal of a workload of no or another subject is
  `workload.not-found` (404), each with a vector. A `never` deploy without `lease_ttl` hashes as on
  `0.33.0`. `cargo xtask check-bundle 0.34.0` holds the enum, the lease bounds, the routes and
  their refusals to the wire crate (`xtask/src/bundle/workloads.rs`).
- The Rust SDK: `WorkloadRestart::OnFailure` and `::Always`, `WorkloadState::Backoff`,
  `WorkloadExitCause::LeaseExpired`, `WorkloadBuilder::lease`, `lease_ttl` and
  `lease_expires_at` on `WorkloadObservation`, and the calls `Client::restart_workload` and
  `Client::renew_workload_lease`.
- The Rust SDK drives the workload routes of `substrate-wire/0.33.0`. `Client::workload(name)`
  returns a `WorkloadBuilder` that sets every member of the deploy (image digest, `argv`, `cwd`,
  `env`, `restart`, `limits`, labels and apertures) and an operation id; `get_workload`,
  `list_workloads`, `stop_workload`, `start_workload`, `delete_workload` and `workload_logs` call
  the other routes, and `workload_events` reads the `workload.*` events of one workload from a
  page of the event feed, with the cursor after the page and its `through_sequence`. Every
  mutation is keyed and replays its stored outcome on a retry. `WorkloadRestart`,
  `WorkloadState` and `WorkloadExitCause` are `#[non_exhaustive]`; `WorkloadRestart` has the one
  variant `Never`. `Machine::workload_supervised()` reads the fact.
- Contract bundle `substrate-wire/0.33.0` (ADR 0056, first slice), which the daemon and the Rust
  SDK advertised before `0.34.0`. It adds seven routes and keeps the 51 routes of `0.32.0`. It publishes workloads:
  a long-lived run of one program from one image, confined exactly as an exec on the host driver
  and supervised by the daemon until it is stopped. The routes are `workloads.deploy`
  (`POST /v1/workloads`), `workloads.list`, `workloads.get`, `workloads.stop`, `workloads.start`,
  `workloads.delete` and `workloads.logs`, under the `exec` scope of a hosted listener. A deploy
  names `name`, `image: {digest}`, `argv`, `cwd`, `env` (kept in the daemon's store for a relaunch,
  never answered), `restart` (`never` alone in this bundle), `limits` (`processes`,
  `memory_bytes`, `cpu_millicores`, no timeout), `labels` and an aperture. A stop sends `SIGTERM`
  to the run's cgroup and kills it after `WORKLOAD_STOP_GRACE_MS` (10000); the log read answers
  the newest lines of a ring of `MAX_WORKLOAD_LOG_BYTES` (8 MiB). A workload does not survive its
  daemon: after a restart the daemon removes every cgroup of a running workload, then relaunches
  it as a new run with `last_exit.cause` `daemon-restart`. The optional fact
  `workload.supervised` is published only where the exec confinement floor and a throwaway
  image-view run were proved. Six refusals are published with a vector each: `workload.unserved`
  (501), `workload.limit` (429), `workload.cpu-over-ceiling` (422), `workload.name-taken` (409),
  `workload.not-found` (404) and `workload.not-stopped` (409). `cargo xtask check-bundle 0.33.0`
  holds each to its wire constant and row (`xtask/src/bundle/workloads.rs`).
- Contract bundle `substrate-wire/0.32.0` (ADR 0059), which the daemon and the Rust SDK
  advertised before `0.33.0`. It adds no route and keeps the 51 routes of `0.31.0`. It publishes OCI images
  received as blobs by digest: `images.create` takes the optional `kind` (`archive`, the default,
  or `oci`), an `oci` record is named by the digest of its manifest and its `size_bytes` is every
  blob summed, and `images.chunk` takes the optional `blob`, the digest of the config or a layer,
  each blob counting its own offset. An `oci` record stages at most `MAX_IMAGE_BLOBS` (130) blobs:
  its manifest, its config and `MAX_IMAGE_LAYERS` (128) layers; an archive is one blob. The
  complete is unchanged on the wire: it compares the total size and the manifest digest, then each
  descriptor with its staged blob (size, then digest), applies the `tar` and `tar+gzip` layers in
  manifest order with their whiteouts into one tree, and removes every staged blob once the tree
  is published. The optional fact `image.oci` is published only where a throwaway two-layer image
  unpacked with its whiteout applied and a run on it read a file. Four refusals are published with
  a vector each: `image.oci-unserved` (501), `image.index-unserved` (422),
  `image.layer-media-type-unserved` (422) and `image.layers-exceeded` (422). A create or chunk
  without the new members serializes and hashes as on `0.31.0`. `cargo xtask check-bundle 0.32.0`
  holds each to its wire constant and row (`xtask/src/bundle/oci_images.rs`).
- The Rust SDK's image client: `Client::upload_image_archive`, `Client::upload_oci_layout` (the
  one manifest an OCI image layout's `index.json` names), `Client::get_image` and
  `Client::delete_image`; `CommandBuilder::image` and `PipeSessionBuilder::image` start a run on
  an image; `Machine::image_oci()`; and `ManagedDaemonBuilder::image_store`.
- Contract bundle `substrate-wire/0.31.0` (ADR 0055), which the daemon and the Rust SDK
  advertised before `0.32.0`. It adds six routes and keeps the 45 routes of `0.30.0`. It publishes images: a root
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

### Changed

- The Rust SDK's `Refusal` has the member `status`, its HTTP status, and its derived equality
  compares it. A refusal the daemon answered carries the status it was answered with. A refusal
  read from the operation ledger (`Client::operation`, or the recovery of a lost answer) carries
  the status the wire's per-code refusal tables publish for its code, so it compares equal to
  the same operation's direct refusal; it is `None` for a code no table names. The serialized
  `Refusal` omits `status` when it is `None`.
- The daemon's Unix socket path names a socket that already listens and is mode `0600`: the
  socket is bound, listening and restricted at a staging name in the same directory and then
  renamed onto the path, so a client finds no path or one that accepts a connection. The test
  helpers that start a daemon take a connection that the socket accepts as its readiness, never
  the path's existence (`readiness::unix_socket_accepts` in `test-support/readiness.rs`).

## [0.29.0] — 2026-11-26

### Added

- Static musl release archives: every release attaches
  `substrate-daemon-<version>-x86_64-unknown-linux-musl.tar.gz` and
  `b10x-substrate-<version>-x86_64-unknown-linux-musl.tar.gz` beside the two `gnu` archives, each
  holding one statically linked executable that runs on any x86_64 Linux, whatever its C
  library. They are built from the Dockerfile's `release-binaries-musl` stage of the same pinned
  image, with OpenSSL compiled in from source; `SHA256SUMS` and its keyless signature cover all
  four archives. Each musl archive also carries `musl-COPYRIGHT`, the licence and copyright
  notice of the musl C library linked into its binary, committed unchanged as
  `licenses/musl-COPYRIGHT`. The musl build selects the packages and targets the `gnu` build
  selects, so both resolve the same dependency features. Before any image tag moves, `release.yml` refuses a musl binary with a program
  interpreter or a dynamic section naming a shared library, or one that does not answer
  `--version` with the release's version in a digest-pinned Alpine 3.24.4 image; a recovery of
  a tag whose source has no musl stage publishes the `gnu` archives alone and says so. The job
  `musl-binaries` of `release-lanes.yml` runs the same build and checks on every pull request
  that changes what they build. The `gnu` archives, their names, their checks and the images are
  unchanged. The binaries keep musl's own allocator until a recorded measurement shows mimalloc
  is not slower on their allocation-heavy path. Held by the musl cases of the `xtask` test
  binary `release_workflow`, which run the release's steps offline against fake `readelf`,
  `docker` and `gh`.
- `substrate_host` builds for `x86_64-unknown-linux-musl`: its three `RENAME_NOREPLACE` renames
  make `renameat2` as the system call (on glibc `rename::tests` compares it with nix's wrapper),
  and its `ioctl` requests and control-message lengths take the type each C library declares.
- `substrate_host::confinement::LimitUnread` and `RunObservation.limit_unread`, and the member
  `limit_unread` of the `run_ended` audit record (design 36 D27). An ended `oci` run whose main
  process ended by `SIGKILL` that neither the adapter nor the embedder sent, and whose runtime
  state holds no `OOMKilled`, names no limit and states `unattributed_kill`. Every other run on
  every adapter states nothing, and a run never has both a limit and the statement. The member
  is no limit: a consumer that counts limit hits counts `limit`. No Rust consumer breaks at
  compile time (`RunObservation` and `RunEnded` are `#[non_exhaustive]`); a reader of the
  serialized record that refuses unknown members refuses a record with the new member. Held by
  `a_sigkill_no_source_explains_names_no_limit_and_is_stated` and the monitor's cases in
  `confinement::oci::tests`, the record's JSON case in `confinement::tests`, and the `oci` lane
  case `ESS confinement oci unattributed kill`, a command that sends `SIGKILL` to itself.
- `scripts/wait-checks.sh` waits for a pull request's checks or a commit's check runs and exits
  by what they came to: 0 when every check succeeded or was skipped or neutral, 1 when one
  ended any other way (a startup failure and a stale check included), 3 when one is still
  pending at its timeout, which is wall time, or none is reported, and 2 when `gh` fails on
  three asks in a row. It is POSIX sh over `gh` and `jq` and only reads. `--from` decides once
  on a list `gh` printed, and the module `wait_checks` of the `xtask` test binary `bot_scripts`
  holds each status on lists recorded from this repository.
- `substrate_host::confinement::RunUsage` and `RunObservation.usage`, and the member `usage` of
  the `run_ended` audit record (design 36 § 3a, D29 to D38). An ended run on `linux`, on
  `systemd` around `linux` and on `systemd` around `local` carries `wall_time_us` (from the
  start to the leader's exit), `cpu_time_us`, `memory_peak_bytes` and `processes_peak`, named
  and counted as the wire's `ResourceUsage`, also beside the limit that ended it and on an
  `Unknown` run. A figure that cannot be read is absent and the others are kept; reading them
  refuses nothing and changes no state. `oci`, `pod`, `local` and `macos` leave `usage` absent.
  An exec that asked for `measurements` takes the three counters from its terminal sample, and
  no wire byte changes: an exec that asked for none still has no `resource.usage`. No Rust
  consumer breaks at compile time (`RunObservation`, `RunEnded` and `RunUsage` are
  `#[non_exhaustive]`; build a `RunUsage` from `RunUsage::default()`); a reader of the
  serialized record that refuses unknown members refuses a record with `usage`. Held by the
  unit cases of `process.rs`, `confinement::systemd`, `confinement::linux` and
  `confinement::tests`, and by the lane cases `ESS confinement linux usage`,
  `ESS confinement systemd local usage` and `ESS confinement systemd linux usage`: a run that
  sleeps one second in eight processes, allocates 64 MiB and spends one second of CPU carries at
  least each figure, and at most what its bounds let it reach, on its observation and on its
  `run_ended`.

### Changed

- `b10x-substrate-host` makes `memfd_create` and `renameat2` as system calls on every Linux C
  library, so a binary that embeds it links against glibc older than 2.27 and against musl. A
  unit test of the crate refuses a source file that calls either C library wrapper outside
  `memfd.rs` and `rename.rs`; on glibc the tests compare the `renameat2` system call with nix's
  wrapper over twelve cases.
- The `oci` adapter reads a container's state once after the runtime client returns, and
  publishes the run's end once that read and the removal are done (design 36 D28). Measured on
  a standard hosted runner on 2026-11-25, 610 memory-bound kills: the flag was at the first read
  in 482 and at no later read within 5 s in the other 128. The `oci` lane's memory case passes
  with either of the two ends design 36 allows, `memory`, or no limit and `unattributed_kill`,
  and prints which it read; any other end fails it.
- Every Linux workflow job runs on a runner image named by its version: `ubuntu-26.04` for the
  gate, the change classification, the chart and namespace lanes, the pages build and the
  release, and `ubuntu-24.04` for the release lanes, as before. The Ubuntu release a job runs on
  moves only with a commit; the image's weekly updates still arrive. `every_job_runs_on_a_runner_image_named_by_its_version` in
  `xtask/tests/release_workflow.rs` holds the table. The documentation site's job runs in the
  website repository's reusable workflow, pinned by commit, which names its own runner. The
  host crate's executable-list lane cases list the directory that holds each tool's file, with
  every symbolic link followed, so a tool kept as a link out of `/usr/bin` (Ubuntu 26.04's
  `ln`, `env`, `cat`, `ls` and `mkdir`) is admitted by the directory it lies in. A case in
  `ess_confinement_linux` holds that rule on a staged directory of links, on any host, without
  privilege or a mount. The staged-mount cases still run on a workstation only: a hosted runner
  grants a user namespace no mount.

## [0.28.0] — 2026-11-25

### Added

- An exec start and a session start carry an executable allow-list and deny-list (design 37):
  `sandbox.exec_subpaths` and `sandbox.exec_denied_paths`, at most `MAX_EXEC_SUBPATHS` and
  `MAX_EXEC_DENIED_PATHS` (64 each) unique entries of 1 to `MAX_EXEC_LIST_ENTRY_BYTES` (4,095)
  bytes. An absent allow-list is no list; a present one holds the run to its program and what
  the entries admit; a deny entry is never executed, also beneath an allow entry. The requested
  and the applied sandbox of the exec record echo both lists as sent. The three wire starts of
  the host driver apply them through the helper of design 35, as an adapter start does. A start
  without the members serializes, hashes and runs as before.
- `substrate-daemon --exec-gate <path>` names the statically linked `substrate-exec-gate`
  helper. It has no default and no environment variable and is refused beside
  `--driver kubernetes`. A helper the host driver's open refuses stops the daemon before it
  binds its socket. Without the flag neither list's fact is published.
- The capability snapshot publishes `confinement.exec-denied-paths` beside
  `confinement.exec-subpaths`, each where the host driver proved it, and `sandbox.requires.facts`
  admits `exec-denied-paths`. The published set of confinement properties is the `linux`
  adapter's proof with no exception.
- The capability snapshot's optional `withheld` says why a fact the deployment was configured
  to prove is absent: at most `MAX_WITHHELD_FACTS` (12) entries of a fact, a cause
  (`file-system-unlisted`, `mount-id-unreported`) and a configuration address
  (`config.exec_gate`, `config.workspace_root`, `config.writable_roots`), each once. An entry
  carries no host path and no file-system type. A daemon whose open withholds the facts starts
  and serves without them.
- A start that names a list is refused before the program starts by one of eight codes, the rows of `substrate_wire::EXEC_LIST_REFUSALS`:
  `exec.sandbox-exec-subpaths-empty` (422), `confinement.exec-denied-paths-without-subpaths`
  (422), `confinement.fact-unserved` (501) at `sandbox.exec_subpaths` or
  `sandbox.exec_denied_paths`, `session.pty-unserved` (501) at `mode`,
  `exec.sandbox-path-unrepresentable` (422), `exec.sandbox-exec-subpath-undeclared` (422),
  `exec.sandbox-program-unlisted` (422) and `exec.sandbox-place-unserved` (501). A list over its
  bound, an empty or over-long entry, an entry written twice and `null` are
  `request.schema-invalid` (422) at the member. The daemon checks the lexical rules and the
  first three codes in that order after `exec.capability-stale`, for every driver, and the
  operation is recorded as refused; the host driver answers the other five for an accepted
  operation, whose recorded state is `terminal` with the refusal as its error. A message names a path of the run's view and a cause by name,
  never a host path and never a file-system type. A start with an execution capsule and a list
  is `exec.sandbox-path-unrepresentable` at `argv`: its program lies beneath `/runtime`, which
  no list can name.
- Contract bundle `substrate-wire/0.29.0` (predecessor `0.28.0`, adds no route, preserves its
  45) publishes the two members on both starts and on the exec record, the fact
  `confinement.exec-denied-paths`, `withheld`, and the eight codes, each with a vector and the
  fact refusal with one per list. One vector replays a start without the members under its
  `0.28.0` request hash. The vector of `exec.sandbox-place-unserved` is published and not
  executed, because no lane has a volume whose place it refuses. `cargo xtask check-bundle
  0.29.0` holds each value to its wire constant and each refusal to its row
  (`xtask/src/bundle/exec_lists.rs`). The daemon, the SDK and the conformance runner advertise
  `substrate-wire/0.29.0` (inner `bundle.json` sha256
  `65bde1870351dfb72d4431d2dd88f0f641e91cc814007d01e0a5250517539bfd`). A client that validates
  a capability snapshot or an exec record against a bundle's schema needs the schema of
  `0.29.0`.
- The executable lists are served on `xfs` beside `ext4`, `overlay` and `tmpfs`
  (`LISTED_FILE_SYSTEMS`; the probe is design 35 § 3.14). `btrfs` stays refused by name.

### Changed

- **Breaking (`b10x-substrate-host` adapter API, design 37):** a confinement profile with more
  than 64 `exec_subpaths` entries is refused `confinement.exec-subpaths-exceeded` (422), on
  every adapter, before any fact is read. Such a profile was admitted before.
- **Breaking (`b10x-substrate-wire` and `b10x-substrate-host` public API, design 37):** six
  public Rust types gain a member, and none is `#[non_exhaustive]`: a consumer that writes
  one as a struct literal, or matches an enum without a wildcard, adds a line. In
  `b10x-substrate-wire`: `ConfinementRequest` and `AppliedConfinement` gain `exec_subpaths`
  (`Option<Vec<String>>`) and `exec_denied_paths` (`Vec<String>`), `CapabilitySnapshot` and
  `CapabilityFacts` one member each for `withheld` and the deny-list's fact, and
  `ConfinementProperty` the variant `ExecDeniedPaths`. In `b10x-substrate-host`:
  `ConfinementError` gains `ExecSubpathsExceeded`.
- A metrics scrape carries at most 593 samples, 587 before: the refusal series gain the six
  codes above that are new to the wire crate.
- The request for the pack budget in the published `gix-pack`, which this repository carries
  as `vendor/gix-pack-0.74.2`, is <https://github.com/GitoxideLabs/gitoxide/issues/3244>.

### Fixed

- A startup probe of the host driver ends when its sandbox has ended. The terminal probe behind
  `sessions.pty` and the egress aperture probe answer that the mechanism is not proved once the
  backend they started is gone. Their deadlines, 10 s and 5 s, are unchanged and bound a sandbox
  that stays and says nothing. No fact changes: a backend that proved a mechanism before proves
  it now. Held by `a_sandbox_that_ends_at_once_ends_the_probe_before_its_deadline` in
  `pty::tests` and in `egress::tests`, each through a backend that exits at once and with half
  the deadline as its bound.

## [0.27.0] — 2026-11-24

### Added

- The wire crate states the bytes the operation ledger reserves for one success result,
  `OPERATION_RESULT_MAX_JSON_BYTES` (524,217), the bounds of the result members a request does
  not set (`MAX_TIMESTAMP_CHARS`, `MAX_RESOURCE_ID_CHARS`, `MAX_OPERATION_ID_CHARS`, the label,
  lease, applied `cgroup`, aperture, usage, refusal and exit-signal bounds), and a
  `widest_json_bytes` on `Exec`, `PipeSession`, `ProcessRecord`, `Workspace`, `FileObservation`,
  `FileAbsence`, `ExecAbsence`, `SessionAbsence` and `WorkspaceAbsence`: the bytes of compact
  JSON of the widest form that result is stored in (ADR 0053 decisions 4, 6 and 7). No answer of
  the daemon changes. Held by the wire crate's `result_width_tests` against the schemas of
  bundle `0.27.0`, and by `the_default_reserve_is_the_published_result_bound` in the store.
- Contract bundle `substrate-wire/0.28.0` (predecessor `0.27.0`, adds no route, preserves its
  45) publishes ADR 0053's result bound: the required fact `operation.result-max-json-bytes`
  (524,217) with the client's counting rule in its description, the refusal
  `operation.result-limit` (429, `exhausted`) on the inputs of the exec, session and
  host-process starts and the v1 file write and delete, the error `operation.result-unrecorded`
  (500, `failed`), the coverage requirement `security.bounds.result`, and published lengths on
  the five minted identifiers (32), an exec refusal's `code` (128) and the process record's
  `argv` items, `cwd` and `env_names` items. Six vectors publish them, each executed against
  the daemon: the five refusals on a machine that states the least reserve a store opens with
  (383 bytes), each run as written on a daemon whose ledger reserves that figure and whose
  `GET /v1/machine` answers it, each request's widest result 144 to 25,240 bytes over it,
  answered exactly, recorded refused and nothing dispatched or changed on the host; and the row that ended `operation.result-unrecorded`, which names its
  operation as every such row the daemon writes does, read exactly. And
  `cargo xtask check-bundle 0.28.0` holds each value to its wire constant
  (`xtask/src/bundle/result_bound.rs`). The daemon, the SDK and the conformance runner advertise
  `substrate-wire/0.28.0` (inner `bundle.json` sha256
  `2cf0b0bd5a96600f4fbc02d2f98c3c76d839e3926399535487bc41f29e219e78`). A client that
  validates a capability snapshot against a bundle's schema needs the schema of `0.28.0`.
- A start of an exec, a session or a host process, and a v1 file write or delete, whose widest
  success result exceeds what the operation ledger reserves for one is refused
  `operation.result-limit` (429, `exhausted`, not retriable, address `result`) before any
  driver is called: the row is recorded refused, no resource row and no lease is written, and
  the same operation id replays the refusal. A request another published code refuses keeps
  that code. Every capability snapshot states the reserve as `operation.result-max-json-bytes`,
  the figure the daemon decides against: `OPERATION_RESULT_MAX_JSON_BYTES` (524,217) for the
  ledger as shipped (ADR 0053 decisions 1 to 5 and 10). The daemon publishes the driver's
  snapshot unchanged, so its digest covers that fact. No application is constructed over a
  snapshot that states another figure than its ledger reserves: `App::new`,
  `App::with_authority` and `App::with_delegated_context` return `ResultBoundMismatch` naming
  both figures, and the daemon does not start with it (ADR 0053, amendment of 2026-11-24).
- `substrate_host::confinement::RunLimit` and `RunObservation.limit` (design 36, story 1): an
  ended or unknown run names the one limit the adapter imposed to end it, `memory`, `cpu_time`,
  `wall_time`, `egress_bytes` or `output_stall`, and a running run and a run that ended on its
  own or on the embedder's signal name none. Where several were reached, the first in the order
  output stall, egress bytes, memory, CPU time, wall time is named. No adapter derives a limit
  from an exit code or a signal alone: `linux` maps the driver's refusal code, `systemd` its own
  CPU and deadline watch and the run cgroup's OOM count, `oci` the container's OOM flag beside a
  signal (a status of 129 to 192 is read as one, and, beside the flag, any status outside 0 to
  128, 193 and above or negative, as `SIGKILL`; where a run ended by a `SIGKILL` the adapter and
  the embedder did not send and the state holds no flag yet, the state is read again for at
  most one second before the end is published), its deadline and its stall, `pod` the
  container's `OOMKilled` beside a signal or an exit code over 128 and its deadline, and `local`
  and `macos` their stall only. Held by unit cases of each adapter's mapping and by lane cases
  that end a run on each bound (`ESS confinement linux limit …`, `ESS confinement systemd …
  limit…`, which `scripts/delegated-lane.sh` requires by name, and the `oci` and `pod` lanes).
- A run ended by a bound is told from one that ended by itself:
  - `systemd` around `local` records a CPU or deadline limit, and kills, only while the run's
    leader has not exited and the embedder has not killed the run, so a run whose leader exited
    first names no limit, also when a bound passes while the adapter still drains the run's tree.
  - `output_stall` is named only where the stall ended the run: on `local`, `macos` and
    `systemd`, where it came before the leader's exit and before the embedder's `KILL`; on `oci`,
    where it came before the runtime client returned and its kill was asked before the
    embedder's `signal(Kill)`; on `linux`, where it came before the child
    exited on its own, whether or not the host driver had taken the exit yet. A program that
    exits on its own and whose unread output then stalls names no limit; `output_stalled` and
    `OutputEvent::Stalled` still report the stall, and the driver's record still carries
    `session.output-backpressure`. The driver marks such a stall in
    `EndOfRun::output_stall_after_exit`, and a `linux` exec so marked names the limit that ended
    it, egress bytes before memory, or none where it ended by itself: the aperture ceiling from
    the new `EndOfRun::egress_ceiling_reached`, memory from the OOM count, which the driver reads
    from the cgroup by itself, also where the run's other counters could not be read.
  - Held by unit cases on a cgroup of files, a held runtime thread, a stand-in pid and a child
    left unreaped, and by `a_local_run_that_exits_0_before_its_unread_output_stalls_names_no_limit`.
- `RunObservation.memory_oom_kills` is reported by `linux` and `systemd`: the run cgroup's OOM
  kill count, read before the cgroup is removed, and absent when it cannot be read. The host
  driver's `ExecObservation` carries it in the new `end_of_run` member (`EndOfRun`), read for
  every exec whether or not it asked for measurements.
- `AuditRecord::RunEnded`, written as `"event": "run_ended"` (design 36, story 3): every run an
  admitted profile with an audit sink starts puts exactly one record of its end into that sink,
  after its `run_started`, whether or not anyone observes or waits on the run, and also when the
  adapter was dropped first. It names the run, the profile, the adapter and its inner adapter,
  the reason a `local` profile is declared insecure, the state (`ended`, or `unknown` where the
  end could not be established), the exit, the limit that ended the run and the run cgroup's OOM
  kill count; an absent member is omitted. The record is written once the run's end is published,
  on a thread of its own named `substrate-run-ended`, so a sink may receive it after `wait`
  returned, and a sink that blocks or panics on it delays neither `wait`, nor another run, nor
  another record, whatever the size of the runtime's blocking pool, on a current-thread runtime
  and with no runtime; a sink that panics is contained where the consumer is built with
  `panic = "unwind"`. The thread enters the runtime current when the run's end was handed to it,
  so a sink that reaches the runtime on `run_started` reaches it on `run_ended`. The run's end
  task waits on a channel until the sink returned; a runtime that drops the task before that
  joins the record's thread, so once a runtime's drop returned, the `run_ended` of every run that
  ended under it is in the sink, and a sink that never returns holds that drop. A sink is a
  synchronous call: it may hand work to the runtime it finds current (a spawn, a channel send)
  and must not wait on that runtime (`Handle::block_on`, a blocking wait for a task, a timer or
  I/O of it), because once nothing drives that runtime (on a current-thread runtime once its
  `block_on` returned, or once its drop began) nothing drives that wait, the sink does not return
  and the drop does not return. On `pod`, `start` and the run's monitor meet in one cell: the
  side that comes second, the publication of the run's end or `start` handing over its value,
  hands the ended record to its thread before it returns, so in either order a runtime dropped
  right after cannot record that run `unknown`. Where the system refuses the thread, the record
  goes to the runtime's blocking pool, or, with no runtime or where that pool is shutting down,
  is written on the calling thread; on every path it is written once and a panicking sink is
  contained. An end task dropped before the run ended, such as at runtime shutdown, writes
  `state: unknown` on the dropping thread, and nothing from a thread that is panicking. A
  profile without a sink starts no task and no thread for it. `observe`, `wait` and every other
  call write no record. Held by thirteen unit cases of the record, its one-shot value, its
  thread and the end task's guard, five `pod` unit cases (the monitor's deadline, the value
  handed before and after the publication with a runtime dropped right after, a publication
  without a value, and a value whose monitor never published), fourteen cases of
  `ess_confinement_local` (among them a sink that blocks on a one-thread blocking pool, a sink
  that panics, a sink that reaches the runtime, a sink that spawns and sends while its runtime
  drops, a runtime dropped while the run runs, a runtime dropped after the run ended under a
  sink that takes 500 ms, the limit the observation names,
  `limit_a_sink_that_waits_on_its_runtime_holds_that_runtimes_drop`, which holds that a sink
  waiting 200 ms on its current-thread runtime's timer still holds that runtime's drop 1 s after
  it began, and its counterpart, where the runtime still drives that timer and the drop returns)
  and lane cases on `linux`, `systemd` around both inner adapters, `oci`,
  `pod` and `macos` (`ESS confinement … run ended`, the delegated ones required by name in
  `scripts/delegated-lane.sh`). The `oci` case runs in the gate's test step; its start and its
  record share what is left of 50 s after the adapter opened.
- `RunObservation.process_limit_hits` and the same member of `run_ended` (design 36, story 2):
  the number of process creations a process bound refused, the `max` counter of `pids.events` in
  the run's cgroup. Where the cgroup has no `pids.events.local`, the kernel counts there every
  creation refused for a process of the cgroup, also by the bound of a cgroup above it, so
  `systemd` runs whose run cgroups share a bound above them each count what that bound refused;
  where it has that file and the cgroup2 mount has no `pids_localevents`, it counts the hits of
  the cgroup's own bound and of any bound beneath it. `linux` and `systemd` report it: on an
  ended run the count read once the leader exited and before the cgroup is removed, and on
  `observe` of a running run the count at that moment, which between the end's read and the end
  of the tree's kill can be higher than the ended count; `0` says the counter was read and
  nothing was refused. A `pids.events` whose `max` line is not `max`, one space and a decimal
  number gives an absent count. `oci`, `pod`,
  `local` and `macos` leave it absent, and so does a read that failed, which never fails
  `observe`. A hit ends no run and names no limit: a run that hits its process bound and then its
  timeout names `wall_time` and a count above zero. The host driver reads the counter for every
  exec, measured or not, into the new `EndOfRun::process_limit_hits`. Held by unit cases of the
  one parser of `pids.events`, which the driver's read and the `systemd` read share (the same 23
  texts through each read), of the driver's read, of the record, of the `linux` observation that
  carries the driver's ended count and of a count that names no limit, by
  `ess_confinement_local` (absent on the observation and on the record), and by lane cases on
  `linux` and `systemd` around `local` (`ESS confinement … process limit hits …`), on `oci`,
  `pod` and `macos` (absent on the ended observation and on the record), and by
  `consumer_surface`'s run held to
  an allow-list and a deny-list that hits its process bound and then its timeout, which
  `scripts/delegated-lane.sh` requires by name.

### Changed

- **Breaking (`b10x-substrate-daemon` public API, ADR 0053):** `App::new`,
  `App::with_authority` and `App::with_delegated_context` return
  `Result<Arc<App>, ResultBoundMismatch>` where they returned `Arc<App>`. The error is
  returned only when the driver's capability snapshot states another
  `operation.result-max-json-bytes` than the ledger reserves for a success result; it holds
  both figures (`published`, `reserved`). A caller takes the value with `?` or handles the
  error.
- **Breaking (`b10x-substrate-host` public API, design 36):** `RunObservation` is
  `#[non_exhaustive]` and has a constructor, `RunObservation::new(run, adapter, state)`, which
  leaves every optional member absent. A struct expression `RunObservation { … }` outside
  `b10x-substrate-host` no longer compiles: write `RunObservation::new(…)` and assign the fields
  it needs, which stay public. A pattern that names every field needs `..`; one that has `..` and
  every field read compile unchanged. `RunLimit` is `#[non_exhaustive]` too, so a `match` over it
  needs a wildcard arm. So is `AuditRecord`: a `match` over it outside `b10x-substrate-host` that
  names every variant needs a wildcard arm (`_ => …`); a `match` that has one, an `if let` or
  `matches!` on one variant, and building a variant compile unchanged. A struct expression of the
  host driver's `ExecObservation` names `end_of_run`.
- `RunState` and `RunExit` implement `Serialize`: a state as its snake-case name, an exit as an
  object whose absent `code` or `signal` is omitted.
- The host driver records an exec's end by these rules where two ends are ready at once: a child
  that exited before its deadline is never recorded timed out (the exit is taken first, and the
  `oci` adapter takes its runtime client's return first in the same way), and a run past both its
  CPU budget and its deadline is recorded `exec.cpu-limit`, not `exec.timeout`. Held by two cases
  of `crates/substrate-host/src/process.rs` that make both ends ready before the supervision is
  polled again.
- A completion whose result the operation ledger cannot record ends its row terminal with the
  error `operation.result-unrecorded` (500, `failed`, not retriable, address `result`): the row
  names the resource, the resource's own record is stored whole, nothing is cut, the run is not
  ended, and the same operation id replays the error. A store opens only with a terminal
  headroom of at least 454 bytes (`StoreConfig::minimum_terminal_headroom_bytes`: the longest
  `terminal_at`, the status charge, that error's widest outcome and the widest resource id), and
  accepts an operation only with an id of at most `MAX_OPERATION_ID_CHARS` characters of the
  wire's operation-id alphabet and a resource of at most `MAX_RESOURCE_ID_CHARS` (ADR 0053
  decision 8).

### Fixed

- A signal to an exec or a session of the host driver whose run has ended, and whose cgroup the
  driver has removed, answers with the run's terminal observation and records no delivered
  signal and no cancellation for a step that reached no process. A cgroup that is there and takes
  no kill still fails the signal `exec.cgroup-write-failed`. Held by three unit cases of
  `crates/substrate-host/src/process.rs` on a paused clock.
- The release workflow reads the hosted lane records from every attempt of the
  `release-lanes.yml` run and takes each lane's record from the newest attempt in which a job
  that concluded `success` annotated it. Before, it read the latest attempt only, so a run
  repaired by re-running one failed lane job was refused for the lanes whose records are on the
  first attempt's check runs.
- `b10x-substrate workspace renew` and `b10x-substrate session signal`, run again with the same
  `--operation-id`, exit 0 and print the stored result, also once the workspace was destroyed or
  the session retired: the daemon replays the stored outcome of the operation. Both commands
  send the mutation by id through two new SDK calls, `Client::renew_workspace_lease` and
  `Client::signal_pipe_session`, as `workspace destroy` does since 0.25.0, and read nothing
  first. A first run that names a workspace or session that does not exist is a refused
  operation recorded under its operation id.
- `b10x-substrate exec run`, run again with the same `--operation-id`, prints the same output
  and exits with the same status, also once its workspace was destroyed. It starts by workspace
  id through the new SDK call `Client::command_in_workspace` and reads nothing first. The stored
  outcome of the start holds the exec's observation; the output is read from the exec's record,
  which outlives the workspace. Once that exec was retired, the retry is refused
  `resource.not-found`, prints no output and exits non-zero. The replay holds while the daemon
  publishes the capability snapshot the first run named, which the start's input carries: after
  a daemon restart the retry is refused `operation.request-conflict` under the same operation
  id, starts nothing, and `b10x-substrate operation show <id>` prints the stored outcome. A
  first run that names a workspace that does not exist is a refused operation recorded under
  its operation id; a `--workspace` word that is not one path segment is refused before
  anything is sent, as `workspace renew` and `session signal` refuse it.
- A confined exec or session start on the host driver holds whatever the processes its
  confinement backend forks do during the start, one that ends before the start returns
  included. The forked child joins the exec's cgroup itself before it executes the backend, so
  every process the backend forks is born inside it and the driver moves none. The backend's own
  start is charged to the run's memory and process bounds; joining and then executing the
  backend was measured at 262144 to 565248 bytes. A child that cannot join does not execute: a
  join the kernel refuses is `exec.spawn-failed`, and a `cgroup.procs` the driver cannot open is
  `exec.cgroup-write-failed`. The driver raises no `exec.process-tree-failed`. No route or
  schema changes.
- The work and the memory of a Git create follow its byte limit, the requested storage limit,
  else 2 GiB (design 21, § *The baseline store*). Five counts are held to a multiple of that
  limit: the bytes that reading the commit, each tree and each file object of the baseline
  whole inflates and makes, once for each place the baseline names the object (64 times the
  limit); the bytes the entries of a pack inflate to while the pack arrives (64 times the
  limit); the bytes of the table of entries the fetch keeps while a pack arrives, 128 for each
  entry, which is its item of 64 bytes and as much again for what the indexing keeps for it
  beside the table, and the lists beside them at what they reserve (the limit); the bytes of
  the objects
  the fetch holds until the entries stored behind them have been made, each at its own length
  (the limit); and the bytes the fetch inflates and makes when it computes the ids (64 times
  the limit). The fetch computes the ids on one thread, so the same pack under the same limit
  gets the same answer every time. A create over one of the counts is refused
  `workspace.git-storage-limit`, and the workspace is proved absent. The first count is held
  where the baseline is checked, before any file object is read. The other four are held in
  `gix-pack`, which the repository carries as `vendor/gix-pack-0.74.2`: the published crate
  with those four counts, selected by `[patch.crates-io]`. The copy also fills the queue of
  its id pass from the table and sorts the entries by id where they lie, so neither keeps a
  list beside the table; the index it writes of a pack is the same bytes. `cargo xtask check-packages` refuses
  a `[patch.crates-io]` entry that `Cargo.lock` does not resolve to, and a lock file that holds
  a second package of the entry's name from any source: the registry, a `sparse+` registry, a
  Git source or another path. Cases run against a source served
  on loopback, with a pack within every other count and over one, at the byte or the entry
  where the count turns, and state a bound on the memory of the test process. Over the indexing
  of a pack within every count that makes the limit wait, the peak resident memory grew by
  3.03 to 3.23 times the limit for a pack that deflates and, on the second indexing of a
  process, by 3.75 to 3.95 times for a pack that does not deflate, whose mapped file is itself
  nearly the limit; six cases hold that growth under four times. Over the first indexing of a
  process, which also pays about 2 MiB once for the pages of its program, the pack that does
  not deflate grew the peak by 3.98 to 4.18 times the limit; that figure is printed and not
  held. A create of
  1,000 files with 50 commits of history is served. No route, schema or refusal code changes.
- `cargo xtask check-packages` holds a rule for replacing a package: only `[patch.crates-io]`
  in the root `Cargo.toml` carries a patch, and the check refuses by name, with the file, the
  key or entry, and what to do: another key under `[patch]` (an index URL in any spelling, a
  registry name, a Git URL) and `[replace]` in `Cargo.toml`; an entry `Cargo.lock` lists under
  `[[patch.unused]]`; two entries that patch one package name; and an entry with neither a
  `path` nor a `git` source. Each entry of `[patch.crates-io]` is held to the lock file, a Git
  entry to its reference. A cargo configuration beneath the root holds only the top-level keys
  `alias` and `profile`, and an alias is a string or an array of strings with no `--config` or
  `--config=<value>` token; a `.cargo` directory holding both `config` and `config.toml`, a
  link included, is refused. The `.cargo` directory and both file names are taken without
  regard to ASCII letter case, as cargo reads them on a file system that compares names
  without it (macOS), and a directory holding more than one such file across the spellings is
  refused, naming every file. The rule holds in every directory the walk enters, a fixture that
  is a workspace of its own included: the macOS tests that build a fixture offline from its own
  `vendor` write the source replacement into the copy they run. Outside the check are
  configuration outside the repository (a file above the root, `CARGO_HOME`, `--config` on a
  command line or in a script or workflow, `CARGO_*` variables), files beneath a directory
  named `target` or `.git`, and what `profile` sets. Held by 28 cases of
  `xtask/src/packages.rs`: 27 on throwaway workspaces, and one that holds that this tree's
  fixture directory has no `.cargo`. On this tree the check reads the two entries and the one
  cargo configuration, `.cargo/config.toml`, and passes.

### Security

Two fixes for defects of earlier releases, each found by a review. Each entry states the rule
that holds from this release on, the releases it concerns and what it leaves open. The entries
under *Added*, *Changed* and *Fixed* above state both in full.

- **Every mutation whose success result the operation ledger stores is decided against the
  bytes the ledger reserves for a success result before its side effect, and a row that was
  accepted always ends terminal**
  ([ADR 0053](adr/0053-a-mutation-is-refused-before-dispatch-when-its-success-result-cannot-be-recorded.md);
  `story:every-success-result-fits-the-ledger-before-its-side-effect`). A start of an exec, a
  session or a host process, and a v1 file write or delete, whose widest success result
  exceeds the reserve is refused `operation.result-limit` (429) before any driver is called:
  the row is recorded refused and nothing is started or changed on the host. The widest result
  of every other mutation is under the published bound of 524,217 bytes, or fits because the
  start decided it: a signal, a stop, a lease renewal, a retire and a destroy are never
  refused for this cause.
  - **Affected:** every earlier release that serves an exec start, a session start, a
    host-process start or the v1 file write or delete, `0.26.0` included.
  - A completion whose result the ledger cannot record ends its row terminal with the error
    `operation.result-unrecorded` (500): the row names the resource, the resource's own record
    is stored whole, nothing is cut and the run is not ended.
  - The v2 file replacement, edit and patch keep the rule and the code of release `0.25.0`,
    `workspace.write-limit`. This entry closes the line that release's *Security* section
    left open for the exec start, the exec signal and the host-process start.
  - **Not covered:** a member counted at its bound makes the figure larger than the result
    that is stored, so a request whose real result would have fitted can be refused. A request
    inside the bound by the count a client computes from the wire crate is never refused for
    this cause.

- **The work and the memory a Git create spends on what its source sends follow the create's
  byte limit, the requested storage limit, else 2 GiB** (design 21, § *The baseline store*;
  `story:git-create-work-and-memory-follow-its-limits`). Five counts are each held to a
  multiple of that limit, and a create over one of them is refused
  `workspace.git-storage-limit` with the workspace proved absent. The fetch computes the ids
  on one thread, so the same pack under the same limit gets the same answer every time. No
  route, schema or refusal code changes.
  - **Affected:** every earlier release that creates a workspace from a Git source, `0.26.0`
    included.
  - This entry closes the line release `0.25.0`'s *Security* section left open for the work
    and the memory of a Git create.
  - **Not covered:** the counts bound what the indexing of a pack holds, and the memory of the
    process is a measured figure beside them. Six cases hold the growth of the peak resident
    memory under four times the limit; over the first indexing of a process, for a pack that
    does not deflate, it grew by 3.98 to 4.18 times the limit, and that figure is printed and
    not held. The daemon does not set the allocator's threshold for giving freed blocks back,
    and what is resident beside a full table of entries under the allocator's defaults was
    not measured (design 21).

## [0.26.0] — 2026-11-23

### Added

- The root of a workspace is the directory `.` on the v1 directory page (ADR 0052).
  `GET /v1/workspaces/{workspace_id}/files/.?mode=directory` lists the root's immediate children
  in name order with the page's `cursor` and `limit_items`, and its result's `path` is `"."`. A
  root with more children than one page is listed completely by following the cursor. ADR 0043
  holds there as in a named directory: an entry the wire cannot name is counted in
  `x-b10x-omitted-entries` on every page, `.git` is neither listed nor counted, and a symbolic
  link is listed as a link. `.` is admitted on that page only: a read in file mode, a write, a
  delete and every v2 file route still refuse it `workspace.path-escape` (422), and the directory
  page still refuses `a/.`, `./a` and `..`. The namespace driver's workspace keeper serves the
  same page. No bundle changes: the request and the result validate against the schemas of
  `substrate-wire/0.27.0`. A daemon or keeper older than this entry answers `/files/.` with
  `workspace.path-escape`, which a client reads as "no root page". In the Rust SDK
  `Workspace::read_directory` and `Workspace::read_directory_with_omissions` take `"."`, and
  `substrate_wire::validate_directory_address` is the rule.

### Fixed

Four fixes of the v2 changes of one file (design 01, § 3.1, *The v2 changes of one file*). No
route, schema or refusal code changes.

- A line patch (`workspace.file.patch-v2`) changes only the lines it names. A line no edit
  names keeps its bytes, its LF or CRLF included; a line an edit writes ends as the line the
  edit names ends; and a file whose every line is deleted is empty. One case is as before:
  deleting a last line that has no line ending leaves the file without one.
- A text edit (`workspace.file.edit-v2`) is refused `workspace.edit-ambiguous` when `old_text`
  starts at more than one offset of the file, also when the occurrences overlap, under both
  match policies: `ana` in `banana` is refused.
- The `diff.text` of a v2 file change is a unified diff that `git apply` applies to the former
  file, when it is not empty, not `truncated` and not `binary`: one hunk with both line ranges
  in its header, at most three unchanged lines on either side of the changed ones,
  `\ No newline at end of file` where a last line has no ending, and `/dev/null` as the former
  file of a file the change creates. A change without a changed line carries an empty text. This
  holds for a path Git admits in a working tree. For a path Git refuses by its own path rule (a
  component it reads as its `.git` directory, such as `.GIT`, `git~1` or `.git.`) the text has
  the same form and `git apply` refuses it by name (`invalid path`). Two changes far apart in
  one file are one hunk, which is `truncated` over 200 lines.
- A v2 replacement with `create_parents` whose write fails removes the directories it created,
  deepest first; a directory that existed before, or that holds an entry the request did not
  create, stays. A replacement with `create_parents` whose write finds the file's directory
  removed by another writer runs once more from its precondition and creates the parents
  again; a second failure is the answer.

## [0.25.0] — 2026-11-23

### Added

- The Rust SDK's command and session builders take `.workdir(..)`, the directory the program
  starts in (design 26). The SDK applies the wire's lexical rule before any request and answers
  `SdkError::Protocol`. An exec start on a host without the `exec.workdir` fact is refused
  `exec.workdir-unserved`. A session start on a host without confinement is refused
  `session.confinement-unavailable` first, before its working directory is read.

### Changed

- In the Rust SDK an identifier is one path segment. Every call that names a workspace, an exec,
  a session, a host process or a reconciliation snapshot by id refuses an id that is empty, `.`
  or `..`, or holds `/`, `?`, `#`, `%` or a control character, with `SdkError::Protocol` naming
  the kind of id, before any request is sent; a handle's own id is held to the same rule.
  `Client::operation` refuses an operation id outside its published form the same way. A call
  therefore reaches the route its method names and no route beneath it. The CLI passes its id
  arguments through these calls.

- The ESS pin is 0.97.4, from 0.86.0 (the six `ess-inputs.yaml` under `spec/`, and `ESS_VERSION`
  and `ESS_SHA256` in `gate.yml`). The host-process suite is regenerated: its 92 scenarios keep
  their ids and twelve change. Eleven create their second instance with the inputs' declared
  examples, `RenewLease/not-live` also sends an ended adopted record, and synthesis records 26
  refusals where it recorded 27. The other suites and the CLI contract keep their bytes, and the
  generated types change only in their header. Measured on a workstation under ESS 0.97.4:
  synthesis of the confinement suite took 28 s (0.86.0: 92 s) and `cargo xtask check-ess` as a
  whole 54 s.

- A Git create whose root name already has a commit-id file or a store is refused
  `workspace.git-target-exists` before any request to the source. A create whose store would
  be larger than the create's byte limit (the requested storage limit, else 2 GiB), or whose
  baseline holds an object whose header states more, is refused `workspace.git-storage-limit`,
  and the workspace is proved absent.
- A Git create whose baseline nests directories deeper than 1,024 is refused
  `workspace.git-path-unrepresentable` before its store is written, and the workspace is
  proved absent.
- A Git create whose baseline names more paths than its inode limit (the requested storage
  limit, else 200,000) is refused `workspace.git-storage-limit` before anything is checked
  out, and the workspace is proved absent. Every entry of every tree counts once for each
  place the baseline names it, a directory that holds nothing included.
- A Git create whose baseline holds a name longer than 255 bytes or a path longer than 4,096
  bytes is refused `workspace.git-path-unrepresentable`. One whose paths together are longer
  than 256 bytes for each path its inode limit admits, or which holds a tree whose header
  states more than 283 bytes for each such path, is refused `workspace.git-storage-limit`.
  Each is refused before anything is checked out, and the workspace is proved absent.
- A Git create whose baseline holds a name with a `/` in it is refused
  `workspace.git-path-unrepresentable`. One that holds a tree which states more than 283
  bytes for each entry it holds, or whose files and links together state more bytes than the
  create's byte limit, each counted once for each place the baseline names it, is refused
  `workspace.git-storage-limit`. Each is refused before anything is checked out, and the
  workspace is proved absent.
- A Git workspace's baseline objects are on disk a second time, compressed, outside its
  reported usage: a Git workspace under a project quota holds at most twice its byte limit.
- The changes observation answers whatever the workspace's `.git/objects` holds. Where the
  reader of 0.24.0 refused `workspace.git-repository-failed` for an object store with a link,
  an entry that is not a regular file, an `info/alternates` file, more than eight nested
  directories or more than 262,144 entries, the observation now answers from the store.
- A Git workspace created by a release before this one has no baseline store. After the
  upgrade both Git observations of it (changes and baseline file) are refused
  `workspace.git-baseline-missing` until the workspace is created again; its files, sessions
  and execs are unaffected.

### Fixed

- `b10x-substrate workspace destroy` run again with the same `--operation-id` exits 0 and prints
  the stored result. It read the workspace before the delete and answered `resource.not-found`.
  The SDK gains `Client::destroy_workspace`, which destroys by id without that read. Only
  `workspace destroy` changes: `workspace renew`, `exec run` and `session signal` still read
  their resource before the mutation, and a retry of one of them after that resource is gone
  answers the read's `resource.not-found`.
- The Rust SDK recovers a Git workspace create whose reply is lost from the operation ledger, as
  it recovers every other mutation. It returned the transport error, without the operation id.
- The Rust SDK's workspace builder takes the source selected last: `git(..).empty()` creates an
  empty workspace and sends no source authority. `empty()` left an earlier Git selection in place.

### Security

Four fixes for defects of earlier releases, each found by a review. Each entry states the rule
that holds from this release on, the releases it concerns and what it leaves open.

- **Both Git observations read the baseline from a store the driver keeps, and open nothing
  beneath the workspace's `.git/objects`** (design 21, § *The baseline store*;
  `story:daemon-holds-the-baseline-objects-of-a-git-workspace`). What that directory holds, and
  what a program running in the workspace does to it during an observation, changes neither
  the answer of the change-set observation and of the baseline-file observation nor whether
  there is one. No route, schema or refusal code changes.
  - **Affected:** every earlier release that serves the two Git observation routes, `0.24.0`
    included.
  - The store is `.substrate-git-baselines/.objects/<root name>/` in the directory that holds
    all workspaces, beside the commit-id file `.substrate-git-baselines/<root name>`. It is
    one pack and its index and holds the baseline commit, every tree it reaches and every
    file and link object those trees name: no history, and no commit of another repository a
    tree records. Directories are mode 0700 and files 0400. It lies in no workspace, is not
    part of a workspace's reported usage and is under no workspace's project quota.
  - A create writes the store after the checkout is verified, then the commit-id file, then
    installs the workspace. Each object is read by its id and checked against it. The store
    is made in a staging directory inside `.substrate-git-baselines` and renamed into place.
  - A Git workspace with a commit-id file and no store has no Git observation: both are
    refused `workspace.git-baseline-missing`. The same refusal answers a store that does not
    hold the commit the commit-id file names, and a store whose pack or index the Git library
    cannot read as one. A store that cannot be opened for any other reason is refused
    `workspace.git-baseline-read-failed`. No observation writes, removes or replaces a store,
    and the driver never reads a file a workspace wrote as a Git object, a pack or the index
    of a pack.
  - A Git create whose fetched pack stores an object behind more than 4,095 entries is refused
    `workspace.git-storage-limit` before the header of any object is read. One whose baseline
    holds objects stored behind more than 64 entries together for each path its inode limit
    admits is refused the same way before anything is checked out, once the headers within
    that bound are read. One whose fetched pack holds an object twice is refused
    `workspace.git-checkout-failed`.
  - The fetch of a Git create allocates for one object no more than the create's byte limit:
    an object that states more ends the fetch `workspace.git-storage-limit`, and an allocation
    within the limit that the host refuses carries the same name.
  - The driver refuses a root name outside the root-name set, `workspace.path-escape`, before
    it writes or removes a commit-id file or a store; a Git create with such a name is refused
    before dispatch.
  - Wherever the driver removes a workspace's commit-id file, it removes the store with it, in
    a build without the `git` feature too. A failed create leaves neither entry, also when its
    staging tree cannot be removed. At start, a driver with a Git source configured removes
    every entry of `.substrate-git-baselines` that is neither the commit-id file nor the store
    of a workspace directory that exists; a staging directory an interrupted write left is
    such an entry. In a build without the `git` feature that start rule is new.
  - Design 23 holds unchanged: a driver with no Git source configured neither reads nor
    removes anything in `.substrate-git-baselines`, at start or at destroy. A Git workspace
    destroyed by such a driver leaves its commit-id file and its store until a start with a
    Git source configured removes them.
  - **Not covered:** how much work and memory a Git create spends on a source before one of
    its limits refuses it (`story:git-create-work-and-memory-follow-its-limits`, a draft).

- **A stored operation outcome is returned to a mutation request only after the recorded grant
  is compared, in every transaction in which such a request can find the row**
  ([ADR 0017](adr/0017-delegated-context-is-verified-before-replay.md)). The comparison
  holds for requests that arrive at the same time: a request that verified another grant than the
  row records is answered `delegated-context.grant-conflict` (409) whichever of them wrote the
  row, and a refusal decided from a request's own envelope or delegated context, such as a
  missing or invalid context, is never replaced by another request's stored outcome. Reads of an
  operation (`GET /v1/ops/{op}`, the event stream) are as before and need no context. The wire
  and the bundle are unchanged.
  - **Affected:** every earlier release that verifies a delegated context, `0.24.0` included,
    in a hosted deployment.

- **A v2 file replacement, edit or patch is written only when its result fits what the
  operation ledger reserved for it.** The daemon decides that before it dispatches the change to
  any driver, and holds the driver's answer to the reserved bytes of JSON, escaping counted, and
  to the `maxLength` the result schema publishes, by cutting the diff and marking it
  `truncated`.
  - **Affected:** every earlier release that serves the v2 file replacement, edit and patch
    routes, `0.24.0` included.
  - A replacement creates the parent directories it asks for directly before the write. A
    replacement refused for its text bounds, its digest, its content, its size or its
    precondition creates no directory.
  - The server itself refuses an `old_text`, a `new_text` or a patch `text` over its published
    `maxLength`, and a replacement `content.data` outside the two lengths its schema publishes,
    as `request.schema-invalid` (422) before dispatch. No wire schema, route or refusal code
    changes, and the request the daemon sends an executor is unchanged.
  - **Not covered:** a replacement whose write fails after its parent directories were created
    (a file name the file system refuses, a quota, a failed rename) leaves those directories
    (`story:failed-file-replacement-removes-the-directories-it-created`, a draft). The success
    results of an exec start, an exec signal and a host-process start are not yet decided
    against the reserve before their side effect
    (`story:every-success-result-fits-the-ledger-before-its-side-effect`, a draft).

- **An exec on the Kubernetes namespace driver is held to what it was admitted for until the
  request that creates its Pod is sent** (design 34 § 6.3). After every wait the start can sit
  in, the driver computes its capability snapshot again and creates the Pod only when that
  snapshot is a valid proof of every fact the start requires, on the node the workspace's keeper
  runs on, and under the binding, the policy set and the Lease of the admission. A proof the
  driver renewed while the start waited serves it when it proves the same facts. Otherwise the
  start is `exec.capability-stale` (422) before dispatch, recorded as refused, and no Pod is
  created. Daemon admission of an exec start takes the facts and the digest from one capability
  snapshot and still refuses a start that names any snapshot but the current one.
  - **Affected:** every earlier release whose namespace driver starts an exec, `0.24.0`
    included.
  - A proof of the namespace driver is valid for a span measured on the driver's monotonic
    clock from the probe that made it, and the next probe is due on that clock. The wall clock
    states `probed_at` and `valid_until` in the snapshot and can only end a proof early, when
    it passes `valid_until`: it never keeps a proof valid. No wire schema, capability fact or
    refusal code changes.

## [0.24.0] — 2026-11-22

### Added

- `ConfinementProfile` carries an executable deny-list, `exec_denied_paths`, beside
  `exec_subpaths` (design 35 § 8). `linux`, `systemd` around it and `macos` enforce it and prove
  the new fact `exec_denied_paths`, which stands directly after `exec_subpaths`; `local`, `oci`,
  `pod` and `systemd` around `local` refuse the profile `confinement.fact-unserved`. The wire,
  the bundle and the daemon are unchanged, and the fact has no wire property.
  - An entry has the form of an `exec_subpaths` entry, and a denied path wins: over a listed
    directory that holds it, over the loader and over the program. A start whose program is
    denied is `exec.sandbox-program-unlisted` (422) before dispatch. On `linux` an entry may be
    absent at the start.
  - On `linux` a denied program is found by where its file lies. It is denied under a symbolic
    link, under a second mount of its directory (`/bin/id` for `/usr/bin/id`) and under a hard
    link in the same directory. `substrate-exec-gate` takes the new option `--deny`.
  - A deny entry holds across the mounts of the view: what is mounted beneath a denied
    directory is denied with it, and a program denied in a file system mounted beneath a
    listed directory is denied there. Where such a mount cannot be compared, a start with a
    deny-list is `exec.sandbox-place-unserved` (501) before dispatch: `mount-covered` or
    `mount-root-deleted` beneath a denied or a listed directory, and `file-system-unlisted`
    beneath a denied one, or for a mount of such a type that is an entry of a directory the
    start expands. The helper expands only the directories on the way to a deny entry, so the
    same mount one directory further from the entry refuses nothing. An allow-list alone is
    unchanged.
  - New refusals at admission, on every adapter and before any fact is read:
    `confinement.exec-denied-paths-without-subpaths` (422) for a deny-list beside an empty
    `exec_subpaths`, and `confinement.exec-denied-paths-exceeded` (422) for more than
    `MAX_EXEC_DENIED_PATHS` (64) entries.
  - Limits: a deny entry fails `execve` of a path, so the loader given a denied program runs
    it and `sh` given a denied script runs it. A run that can write a listed directory copies
    a denied program there and runs the copy. A hard link that existed before the start in
    another listed directory runs.
    **In a listed directory a run can write, a deny entry holds for the files that exist at
    the start, under the names they have then.** A listed directory that holds a denied path
    is expanded into one rule per entry, and a directory inside it that holds no denied path
    gets one rule: what the run creates in it executes, and the rule moves with a rename. So
    a file the run creates or moves can run under any name, the denied name included
    (`copied after a rename 0`, `linked 0`, `renamed 0`). A new file in the expanded directory
    itself has no rule (`copied 126`), and a program rebuilt there loses the right. Nothing
    runs that the run could not already run by copying it into a listed directory it can
    write. A deny-list is exact only where the run cannot write.
    A start with a deny-list reads every directory it expands, and ends with status 125 where
    one cannot be read. Its standard error is then one line that names the directory in the
    run's view, `substrate-exec-gate: cannot read the directory "<path>": <cause>`, which a
    consumer may match.
    **Never list a lower directory of an overlay that is also in the view**: a program denied
    in the overlay runs from the layer.
  - On `macos` the entries are Seatbelt deny rules after every allow. They were read and run
    only in the hosted macOS check; how Seatbelt matches a deny entry in another letter case
    on a case-insensitive volume is not verified.

### Changed

- **Breaking (`substrate-host` public API, design 35):** `FACT_ORDER` changes type from
  `[Fact; 13]` to `[Fact; 14]`; code that names the array type or relies on its length breaks.
  `ConfinementError` gains the variants `ExecDeniedPathsWithoutSubpaths` and
  `ExecDeniedPathsExceeded`, so an exhaustive match gains two arms. `ConfinementProfile` gains
  `exec_denied_paths`, `ExecListProof` gains `denied_paths`, `seatbelt::BuildProof` gains
  `exec_denied_paths` and `substrate_exec_gate::Lists` gains `deny`, so a literal of each that
  names every field gains one.

- The Git change-set observation compares the worktree with the tree of the baseline commit the
  daemon holds (design 21, *What the change-set observation reads*). Its answer differs from the
  earlier reader's in these cases:
  - A tracked path is unchanged only when the hash of its content equals the baseline's object
    id. Every tracked file is hashed in each observation, and an index entry flagged
    assume-unchanged or skip-worktree does not hide a changed file.
  - The index labels a path `added` or `conflicted` and decides nothing else, neither whether a
    path changed nor whether it is listed: a change that is staged while the worktree holds the
    baseline's bytes is not listed, and a path the index no longer records is compared like any
    other tracked path. An index entry that records another repository's commit is honoured
    only at a path where the baseline's tree records one; elsewhere the path and everything
    beneath it are compared and listed.
  - The workspace's attributes and filters are not applied: a path marked `-diff` gets a textual
    patch, and no line-ending conversion precedes the comparison.
  - `core.fileMode` is not applied: a changed executable bit is always reported.
  - The daemon user's own ignore file and a `core.excludesFile` are not applied.
  - Rules beyond the first 1 MiB of an ignore file do not apply.
  - An untracked directory that holds a `.git` entry of its own is neither entered nor listed;
    the earlier reader failed the observation.
  - A side over `max_file_bytes` has `binary` set and no patch text.
  - `current.oid` is present whenever the worktree side was hashed, a tracked file over
    `max_file_bytes` included.
  - A tracked path that is not UTF-8 fails the observation whether or not it changed.
  - One observation hashes at most 1 GiB of tracked files and baseline objects to compare, in
    the byte order of their paths, and beside that the worktree side of each listed item within
    `max_file_bytes` (at most `max_files` × `max_file_bytes` more). What could not be compared
    is reported as changed, never as unchanged, and the answer is marked: a tracked file larger
    than what is left of the 1 GiB is reported `modified` with `binary` set, no text and no
    `current.oid`, the answer is marked `truncated`, and the comparison goes on with the next
    path. A baseline object larger than what is left ends the answer there, marked `truncated`.
  - Directories nested deeper than 100 are not entered and the answer is marked `truncated`.
  - An object store that holds `info/alternates`, a link, an entry that is neither a directory
    nor a regular file, directories nested deeper than eight or more than 262,144 entries is
    refused `workspace.git-repository-failed`.

### Security

- **A confined run could change what the disk holds of a file without moving any of its stat
  facts**
  ([ADR 0050](adr/0050-the-floor-refuses-the-ioctl-requests-that-exchange-file-blocks.md)). A
  program in a run with a writable mount on `ext4` could call `ioctl(EXT4_IOC_MOVE_EXT)`, the
  request `e4defrag` uses, on two files it may write. It needs no capability. Observed in a run on
  the `linux` adapter: the call returned 0, one file read as zeros from disk, and device, inode,
  size, modification time and change time of both files stayed as they were. Until the page
  cache dropped the file, every reader still got the old content, so a digest, a review or a
  commit made after the run could describe bytes the disk no longer held. Nothing that decides
  by stat facts, as Git's index does, sees such a change.
  - **Affected:** every earlier release with confined execution, `0.23.0` included: the host
    driver's execs and sessions, and the `linux` confinement adapter since `0.12.0`, alone or
    inside `systemd`.
  - **Now refused:** the seccomp program of every confined run and session (exec, pipe session
    and pty session) answers `EXT4_IOC_MOVE_EXT` (`0xC028660F`), `XFS_IOC_SWAPEXT`
    (`0xC0C0586D`) and `F2FS_IOC_SEC_TRIM_FILE` (`0x4018F514`) with `EACCES` before the kernel
    looks at the descriptor, on every file system and whatever the profile asks. It is part of
    the floor: no fact, no profile member and no wire change. Two of the three were read from
    the kernel source (v6.18) and not run, because no XFS and no f2fs file system was at hand:
    `XFS_IOC_SWAPEXT`, which exchanges the whole content of two files and sets no time, and
    `F2FS_IOC_SEC_TRIM_FILE`, which erases the blocks a file keeps mapped and sets no time and
    no size. The cases hold only the filter's answer for those two. Run, each with
    `EXT4_IOC_MOVE_EXT` called on two files of an `ext4` workspace and refused: an exec, a pipe
    session and a pty session of the host driver, and an exec on the `linux` adapter. A program
    that defragments a file or erases its blocks in place inside a run now gets `EACCES`.
  - **Not covered:** the `oci` and `pod` adapters and the namespace driver's exec pods, whose
    runtimes' default seccomp profiles pass all three requests
    (`story:oci-and-pod-refuse-the-ioctls-that-exchange-file-blocks`, a draft); `local` and
    `systemd` around `local`, which install no filter and promise no confinement; host processes,
    which are unconfined by contract; and a request of the same kind that ADR 0050's survey did
    not find.

- **A start could bind the daemon's own private paths into a run as a read-only source**
  (ADR 0010 and ADR 0033, amendments of 2026-11-22). A read-only root and a read-only file name a
  host path in the request, and the daemon checked the path's form, its mount point and the
  fact, not what the path was. A caller allowed to start an exec could therefore name the
  daemon's state directory, the workspace root with every other workspace beneath it, or its
  key material, and read it inside the run. A writable root has been refused for such a path
  since ADR 0038. Read from the source; no run of it was made before the change.
  - **Affected:** every earlier release in which the daemon publishes `exec.read-only-roots` or
    `exec.read-only-files`, `0.23.0` included, where a caller holds less than the daemon's own
    view of the file system: a hosted deployment. On the local socket the caller is the daemon's
    own user.
  - **Now refused:** before dispatch, when a read-only root's host path equals, lies under or
    contains a path the daemon keeps private, or a read-only file's host path equals or lies
    under one: the state directory (the parent of `--state`), the workspace root, the TLS
    private key, the static-bearer file, every secret-slot source, the namespace driver's
    kubeconfig, the API socket and the delegated cgroup root. The answers are the published
    `exec.read-only-root-absent` and `exec.read-only-file-absent` (422), each with a message
    that names no path; no bundle changes.
  - **Not covered:** which other host paths a caller may name. ADR 0010 makes the source
    caller-selected, so a path outside that set which the daemon's user can read is still
    admitted (`story:read-only-mount-sources-are-declared-by-the-operator`, a draft that needs
    an ADR). A consumer that opens the host driver in process is not reached by the daemon's
    admission. A second name for a private object made on the host, by hard link or bind mount,
    is not compared.

- **The Git change-set observation could return content from outside the admitted workspace**
  (design 21, *What the change-set observation reads*). The observation opened the workspace's
  repository with the Git library, which took from the workspace's own repository metadata
  which directory to compare and how to read an entry. A program in a confined run can write
  that metadata, so a later observation of the workspace could return, as a patch, content of
  files the daemon's user can read outside it, another workspace's among them, and content
  over the per-file bound. Shown by cases that were red on the earlier reader.
  - **Affected:** every earlier release that serves the Git change-set observation, `0.23.0`
    included, for a Git workspace a confined run or a Git writable root can write.
  - **Now:** every byte and every size an answer returns comes from a file beneath the
    workspace's root or from an object checked against the baseline commit the daemon holds.
    The workspace's own repository metadata decides neither which directory is read, nor how an
    entry is read, nor whether a path changed, and its index removes no path from the answer.
    `max_file_bytes` bounds the text of each worktree file, link and baseline object a patch is
    rendered from, an ignore file is read to 1 MiB, and one observation hashes at most 1 GiB to
    compare and at most `max_files` × `max_file_bytes` for the items it lists. The entries
    under *Changed* list where an answer differs from before.
  - **Not covered:** the check of the workspace's object store holds while no program runs in
    the workspace. While one runs, an observation gives no guarantee of an answer, and still
    returns no byte and no size that was not checked
    (`story:daemon-holds-the-baseline-objects-of-a-git-workspace`, a draft). The Git library
    reads the index, the baseline's commit and tree objects and the stored file of each object
    whole, each to its apparent size, which a storage limit that counts blocks does not bound
    (`story:git-read-limits-bound-the-work`, a draft). The baseline-file observation is
    unchanged; it returns only the object the daemon-held commit names.

- `url` moves from 2.5.8 to 2.5.9 in `Cargo.lock`, and `form_urlencoded` from 1.2.2 to 1.2.3
  with it, for [RUSTSEC-2026-0592](https://rustsec.org/advisories/RUSTSEC-2026-0592.html): in
  2.5.8 `Url::origin()` on a deeply nested `blob:` URL overflows the stack, which ends the
  process. The host driver's Git transport calls `Url::origin()` on the URL of each transport
  request (`crates/substrate-host/src/git/network.rs`), in a build with the `git` feature.
  Whether a Git server can make that URL a nested one was not established. Affected: every
  earlier release with a Git source, `0.23.0` included.

## [0.23.0] — 2026-11-21

### Added

- The `linux` confinement adapter, and `systemd` around it, can hold a run to an executable
  allow-list (design 35). A profile with a non-empty `exec_subpaths` executes only its literal
  program, the host's ELF loader and what the entries name; any other `execve` fails inside the
  run with `EACCES`. The wire, the bundle and the daemon are unchanged: no wire start carries a
  list, and the daemon does not publish `confinement.exec-subpaths`.
  - The fact `exec_subpaths` is proved only where the embedder names the new helper
    `substrate-exec-gate` (package `b10x-substrate-exec-gate`) in the new
    `HostConfig.exec_gate`, and the open-time probe held a run to a list with it. It needs
    Landlock ABI 2 (Linux 5.19). Cargo does not build a dependency's binary: build the helper
    from the revision you pin, and install a copy, because cargo's own output has a second hard
    link and is refused.
  - **The helper must be statically linked**, for example
    `cargo build --release -p b10x-substrate-exec-gate --target x86_64-unknown-linux-musl`. A
    helper whose program headers hold `PT_INTERP`, which cargo's default build has, and a file
    that is not an ELF image of the driver's own machine with a readable program header table,
    are refused `config.exec-gate-invalid` at the open: a loader would
    run before the helper and read files a profile can mount, `/etc/ld.so.preload` among them.
    So is an image the kernel does not start (a type other than `ET_EXEC` and `ET_DYN`, a
    program header size that is not its class's, no program header or more than one 4 KiB
    page of them), which bubblewrap would hand to a shell.
    A start with a list and a controlling terminal is refused `session.pty-unserved`, and one
    with a declared mount at or beneath `/.substrate-exec-gate`, where the helper is bound, by
    the code its kind has for a mount the driver owns.
  - An entry admits a file by where the file itself lies: a symbolic link in a listed
    directory that points outside it is not admitted. On Ubuntu 26.04 `ln`, `env`, `cat`, `ls`
    and `mkdir` in `/usr/bin` are such links, into `/usr/lib/cargo/bin/coreutils`.
  - On a start with a list the run's variables reach the run's program and no program before
    it: the driver gives them to the helper as `--env <name> <value>` operands and gives
    bubblewrap no `--setenv`, and the helper refuses to run when a variable other than `PWD`
    is in its own environment. No variable is refused by name. An object that `LD_PRELOAD`
    names is still loaded into every allowed dynamic program; an `execve` it makes of an
    unlisted path fails.
  - **An empty list differs by adapter.** On `linux` it runs every program of the run's view, as
    before; on `macos` it runs only the program.
  - An entry is a path of the run's view, not a host path: relative beneath `/workspace`,
    absolute beneath `/usr`, `/bin`, `/lib`, `/lib64`, `/workspace` or the mount of a declared
    root or file. It must exist at the start. The program is an absolute path when the list is
    not empty.
  - Limits: an allowed interpreter runs any script it can read, the loader run as a program
    loads any file, and a listed directory does not reach through a second mount of a part of
    it, so a profile lists `/usr/bin` and not `/usr`.
  - New refusals: `config.exec-gate-invalid` (422) and `config.exec-gate-unserved` (501) at the
    open, and `exec.sandbox-place-unserved` (501) at the start of a profile with a list.
    `exec.sandbox-path-unrepresentable` and `exec.sandbox-exec-subpath-undeclared` are new on
    `linux`; the first also answers a program, a loader, an entry or a writable mount whose
    path in the run's view is longer than 4095 bytes.
  - Write `workspace_root` and every `writable_roots` path without `..` and `.`: with
    `exec_gate` set, such a path that does not exist yet is refused at the open,
    `config.exec-gate-unserved` with the cause `path-unopenable`.
  - Whether one path lies in another is decided from the mount table, on `ext4`, `overlay` and
    `tmpfs`. With `exec_gate` set and a path of the open on another file-system type, the
    adapter opens without the fact; `AdapterFacts::withheld` and the `confinement.fact-unserved`
    refusal name the cause, the path and the type.
  - When a base directory (`/usr`, `/bin`, `/lib`, `/lib64`) shows a workspace, the `linux`
    adapter opens without the fact `exec_subpaths` and its proof names no cause; every start
    with a list is still refused `confinement.fact-unserved` before dispatch. Naming the cause
    is planned as `story:linux-adapter-names-why-the-list-fact-is-absent`.

### Changed

- `confinement::linux::proof` takes a second argument, `&ExecListProof`.
  `ConfinementError::FactUnserved` gains the field `withheld`, and `AdapterFacts` the public
  field `withheld`, serialized only when it is not empty; both hold the new
  `confinement::FactWithheld`. An embedder that builds the variant, or names both of its fields
  in a pattern, changes one line.

### Fixed

- The executable allow-list's checks of what a run can write follow the mounts (design 35
  D30). The defect is on `main` since pull request 241 (2026-11-21), with the allow-list
  itself, and **no release contains it**. The `linux` adapter asked whether something lies in
  a location a run can write by that location's own place alone, so a file system mounted
  beneath `workspace_root`, a declared writable root or a workspace counted as outside it,
  although a run that is given the location writes what is mounted there. Four checks had the
  gap:
  - a read-only root declared on such a mount, or one that holds a mount on which a declared
    writable root lies, was classed as safe to follow. A symbolic link a run had left there,
    listed by a later profile, admitted what it named: all of `/usr/bin` for a link to it;
  - the helper `substrate-exec-gate` installed on such a mount passed the open;
  - an entry that resolved onto such a mount was not refused by the driver, nor by the helper
    for a mount beneath a writable mount of the run's view.

  Each now asks the places the location reaches: its own, and the root of every mount that
  is mounted beneath it, read from the parent IDs of the mount table. Where that cannot be
  established for a location a run can write, the answer is the one a place has, with the
  mount point in its text, `cannot establish where <mount point> is attached: <cause>`:
  `exec.sandbox-place-unserved` (501) at a start with a list, `config.exec-gate-unserved`
  (501) at the open, and status 125 from the helper. A tenth cause, `mount-covered`, names a
  mount beneath such a location that a later mount hides or that lies under a stack; it
  refuses the open. The host directory of a read-only root, and `/usr`, `/bin`, `/lib` and
  `/lib64`, are never refused for a mount beneath them while they show nothing a run can
  write: such a mount is counted by what the mount table says it shows, which can only make
  the directory count as one a run can write. A directory that does count as one is asked
  like every other location a run can write, and a mount beneath it that cannot be compared
  refuses the start `exec.sandbox-place-unserved` (501) with the cause and the field the
  mount was declared in, before anything is dispatched.
  A start without a list reads no mount table, as before.
  The cases that stage a mount ran on a workstation only: a GitHub-hosted runner grants a user
  namespace no mount, and its confinement lane lists them as absent, not passed; the cases on
  synthetic mount tables and the cases without a mount ran there.
- **A symbolic link on a file system of a type other than `ext4`, `overlay` and `tmpfs` is
  no longer followed.** Also on `main` since pull request 241, and in no release. A mount of
  such a type is compared with nothing, so a link a run had left on one, mounted beneath a
  workspace and again beneath a read-only root, was followed out of that root: a profile
  that listed the link ran what it named. Every symbolic link that a listed path, the
  program or the loader resolves through is now placed like the path's end, by the driver
  before dispatch and by the helper in the run's view. A link that has no place refuses the
  start `exec.sandbox-place-unserved` (501) with the cause, `file-system-unlisted` and the
  type for such a mount, and the helper exits 125; a link in a place a run can write is
  refused as before, and now by the helper as well, which checked only where a path ends.
  The same file system of such a type mounted beneath a workspace and beneath a read-only
  root also makes that root count as one a run can write.
- **A listed path that passes through a directory a run can write is refused**, also where
  it ends outside every such directory: a link in a read-only root to `/workspace/../usr/bin`
  is such a path. Also on `main` since pull request 241, and in no release. A run that
  shares the directory could rename what it holds while the helper resolved the path, and
  move the path's end to a directory nothing had judged. The driver refuses the start
  `exec.sandbox-path-unrepresentable` (422) and the helper exits 125; a directory on the way
  that has no place refuses like a link that has none. The helper no longer asks the kernel
  for `..`: it keeps the directories of its walk open and steps back to the one before, as
  the driver resolves the same text.
- **Every entry and the program are placed where they end, whatever the mount they lie
  in.** One in a workspace or another mount a run can write was opened and not placed, so an
  entry that ended on a file system of a type other than `ext4`, `overlay` and `tmpfs`
  mounted there was admitted. It is refused `exec.sandbox-place-unserved` (501) now, and by
  the helper with status 125.
- `substrate_exec_gate::place`: `Unestablished` gains the public field `asked` (the new
  `Asked`) and `Cause` the variant `MountCovered`. New and public, for the host driver:
  `MountTree` (`table`, `reaches`, `reaches_as_written`), `Reach` (`holds`, `overlaps`),
  `Unlisted` and `MountTable::into_tree`. `Reach::places` and
  `MountTable::into_tree_as_written` are public for test code and hidden from the
  documentation. `Relation`, `Place::relation`, `Place::lies_in`, `MountTable::lies_in` and
  the free function `place`, which pull request 241 made public and no release contains,
  have no user outside the module and are private to the crate again.

## [0.22.0] — 2026-11-20

The contract bundle moves to `substrate-wire/0.27.0`, which adds no route and raises three
bounds: one run selects up to eight egress apertures, a deployment declares up to twelve, and a
start declares up to eight read-only roots. A client pinned to `0.26.0` must move with it.

### Changed

- One run selects up to eight egress apertures (`MAX_EGRESS_APERTURES`, was four), a deployment
  declares up to twelve (`MAX_DEPLOYMENT_EGRESS_APERTURES`, was six and now a wire constant), and a
  start declares up to eight read-only roots (`MAX_READ_ONLY_ROOTS`, was four), by the 2026-11-20
  amendments of ADR 0013 and ADR 0010 (#236). A GitHub box already selected four apertures and
  could add no package-registry egress. The daemon, the SDK and the conformance runner advertise
  the successor bundle `substrate-wire/0.27.0` (inner `bundle.json` sha256
  `b55318e0570a116776839f2bf105f017737b642cbd71027d1fe5d20e785ff3b7`), which adds no route and
  publishes the three bounds; its `exec.egress-apertures` fact list is bounded by the deployment
  bound, where `0.26.0` and earlier bounded it by the run's four and so refused the snapshot of a
  daemon declaring five or six. A client pinned to `0.26.0` must move with it. Bundles `0.21.0` to
  `0.26.0` keep their bytes; their sources state the old bound as a literal.
- The release reads the four lane records (confinement, quota, chart node profiles, namespace) from
  `release-lanes.yml`'s hosted run for the tagged commit; a recovery input and then a tag trailer
  still take precedence per lane.

### Fixed

- The systemd local-run case of the delegated lane holds its leader under dash: a fork refused at
  `pids.max` no longer ends the leader on a Debian-family host (#230). A test defect; the adapter
  and the host were right.
- The gate's tests phase fetches every target's dependencies before the workspace tests, so a cold
  runner cache no longer fails the offline `cargo tree --target all` case.

## [0.21.0] — 2026-11-19

The wire, the contract bundle (`substrate-wire/0.26.0`) and every published route are unchanged.
A deployment declares up to six egress apertures; a confined run on a Debian-family host finds
its `/etc/alternatives` tools; the daemon's `--tmp-bytes` sizes every run's `/tmp`. Four RustSec
advisories are taken.

### Changed

- A deployment may declare up to six egress apertures (`MAX_DEPLOYMENT_EGRESS_APERTURES` in the
  daemon, ADR 0013 amendment); one run still selects at most four (`MAX_EGRESS_APERTURES`, wire and
  bundles unchanged). A host serving GitLab and GitHub instances declared five and the daemon
  refused to start (#225).

### Added

- The Rust SDK's command, `pipe_session` and `pty_session` builders gain `writable_root`, repeatable
  like `read_only_root`, and send the roots in the order given; the SDK re-exports `WritableRoot`,
  `WritableHostRoot`, `WritableGitRoot`, `AppliedWritableRoot` and `MAX_WRITABLE_ROOTS`. More than
  `MAX_WRITABLE_ROOTS` roots are refused before the request is sent. The wire, the bundle and the
  daemon are unchanged.
- The Rust SDK's command, `pipe_session` and `pty_session` builders gain `apertures`, which selects
  several declared egress apertures in order (design 26 § 2); the n-th is reached in the run at
  `127.0.0.n`. One name is still sent as `aperture`, so an existing start serializes as before.
  The wire, the bundle and the daemon are unchanged.
- The daemon's `--tmp-bytes BYTES` (`SUBSTRATE_TMP_BYTES`) sizes every confined run's `/tmp`
  (#224, ADR 0049); absent keeps the kernel default, half the RAM. Startup refuses a size under one
  MiB as `config.tmp-bytes-invalid`, and a size with a bubblewrap that does not take `--size` as
  `config.tmp-bytes-unserved`. The wire and the bundle are unchanged.

### Fixed

- A confined run on a Debian-family host finds `cc`, `awk`, `which` and every other `/usr/bin`
  name that links through `/etc/alternatives`: the Linux base view now binds the host's
  `/etc/alternatives` read-only when it has one (#223, ADR 0049). Nothing else of `/etc` joins it.

- Tests make their FIFOs with `nix::unistd::mkfifo` instead of running `mkfifo`, which on the CI
  runner now refuses a non-UTF-8 path ("invalid UTF-8 was detected in one or more arguments") and
  failed the omitted-entries suite before the daemon was reached. Test-only change.

### Security

- `libz-sys` is 1.1.33, taking zlib's fix for
  [RUSTSEC-2026-0544](https://rustsec.org/advisories/RUSTSEC-2026-0544.html), a heap buffer
  overflow in `gzwrite` after a write stall. The host driver's Git stack links it through
  `curl-sys`.
- `rusqlite` is 0.41.1 and the bundled `libsqlite3-sys` 0.39.1, taking SQLite's fix for
  [RUSTSEC-2026-0459](https://rustsec.org/advisories/RUSTSEC-2026-0459.html), uninitialised memory
  read through the WAL. The daemon's ledger and the SDK's store link this SQLite.
- `rmcp` is pinned at 3.9.0, taking the fixes for
  [RUSTSEC-2026-0461](https://rustsec.org/advisories/RUSTSEC-2026-0461.html),
  [RUSTSEC-2026-0457](https://rustsec.org/advisories/RUSTSEC-2026-0457.html) and
  [RUSTSEC-2026-0462](https://rustsec.org/advisories/RUSTSEC-2026-0462.html). All three are in the
  Streamable HTTP transports and the OAuth client, which the model-only pin of `substrate-mcp`
  does not compile, so no shipped binary was reachable through them.
- `THIRD_PARTY_LICENSES.html` names the new versions.

## [0.20.0] — 2026-11-05

The wire, the contract bundle (`substrate-wire/0.26.0`) and every published route are unchanged.
`b10x-substrate-host` gains two default features, so a consumer that needs only confinement can
leave out Git and Kubernetes. The two remaining egress reaps retry through an interrupted wait, and
the ESS pin moves to 0.86.0.

### Added

- `b10x-substrate-host` declares the features `git` (gix, git2 and curl) and `kubernetes`
  (`b10x-substrate-kubernetes-client`), both on by default, so every existing consumer, the daemon
  included, builds and behaves as before.
  - A consumer that needs only `substrate_host::confinement` sets `default-features = false`. Its
    normal dependency tree then holds 116 packages instead of 315, with none of gix, git2, curl,
    openssl, rustls, aws-lc or the Kubernetes client.
  - Without `git`, the probe publishes no `workspace.git`, and a Git source or Git root is refused
    as unserved.
  - Without `kubernetes`, opening the `pod` adapter is refused `confinement.adapter-unserved`,
    naming the feature.
  - Every public item is the same under every feature set.
  - `cargo xtask check-packages` admits exactly these two host features, with both as the
    default, and refuses a no-default host tree that names gix, git2, curl, openssl-sys or the
    Kubernetes client.
  - The gate lints the host crate with no default features and runs its `host_features`,
    `ess_confinement_local` and `consumer_surface` cases in that build.
  - The CLI's dependency on the host crate takes no default features; the CLI uses neither.

### Fixed

- Dropping an installed egress aperture reaps its forwarder even when a signal handler installed
  without `SA_RESTART` interrupts the wait.
- The startup probe that proves the egress mechanism reads its child's real exit status, so an
  interrupted reap, or a child ended by a signal, is never read as "reached".
- All three reaps share one helper that waits again on `EINTR` and ends on any other error.

### Changed

- The ESS pin is 0.86.0 (`spec/*/ess-inputs.yaml`, and `ESS_VERSION` and `ESS_SHA256` in
  `gate.yml`). The committed suites are regenerated: their refusals are unchanged, and 0.86.0 adds
  `expect_no_error` steps.

## [0.19.2] — 2026-11-04

Fixes only; the wire, the contract bundle (`substrate-wire/0.26.0`) and every published route are
unchanged. A bare exec refusal from the Kubernetes namespace driver keeps a denied `create` named
when the following access review fails, a refused egress aperture install reaps its forwarder
through an interrupted wait, and the namespace lane settles a workspace create whose outcome is
unknown.

### Fixed

- When the Kubernetes namespace driver's `SelfSubjectAccessReview` denies `pods/exec` `create` and
  the following `get` review is refused, fails, answers no `allowed` or does not answer within the
  5 s bound, the bare exec refusal names the `create` denial before it says the refused verb is
  unknown, and keeps the API's answer (design 34 § 7.1).
- A refused egress aperture install reaps its abandoned forwarder even when a signal handler
  installed without `SA_RESTART` interrupts the wait, so no refused install leaves a zombie.
- `cargo xtask namespace-lane observe` settles a workspace create answered 500
  `operation.outcome-unknown` in its same-named-object and foreign-uid cases by reading the
  operation to its end, as design 01 § 6 asks, instead of failing the case and leaving the
  workspace's keeper Pod and claim behind.
- `cargo test -p b10x-substrate-daemon --test tls_listener` no longer fails
  `adversary_dispatch_counts_one_admission_and_no_replay` with `Connection reset by peer (os error
  104)`. The test's readiness wait now retries a connect the starting daemon resets, as it already
  did for a refused connect, within the same readiness deadline.
- `security_review_systemd_linux_run_reaches_no_user_manager_and_keeps_the_floor` passes on a host
  that has a tunnel module such as `ipip` loaded. That module puts a down, unaddressed fallback
  device (`tunl0`) in every new network namespace. The case now reads each interface's state and
  tolerates such a device only while it is down and not up. Any other interface, or a fallback
  tunnel that is up, still fails it. `scripts/delegated-lane.sh` runs this case, so the
  `Confinement-lane:` record a release needs can be made on such a host.

### Security

- `pulldown-cmark` is 0.13.6, taking the fix for
  [RUSTSEC-2026-0433](https://rustsec.org/advisories/RUSTSEC-2026-0433.html), quadratic parsing of
  nested image wikilinks. Only `xtask` depends on it, and `check-links` parses the repository's own
  Markdown with `Options::all()`, which turns on `ENABLE_WIKILINKS`. No shipped crate is affected.
  `THIRD_PARTY_LICENSES.html` names the new version.

## [0.19.1] — 2026-11-02

Fixes only; the wire, the contract bundle (`substrate-wire/0.26.0`) and every published route are
unchanged. The Kubernetes namespace driver no longer reads an undecided access review as a denial or
publishes an older probe over a newer one, the `pod` adapter sweeps a written `NetworkPolicy` once a
replay shows its run stopped, and an egress aperture install sees its forwarder die at once.

### Changed

- The ESS pin moves from 0.80.0 to 0.81.0.

### Fixed

- The Kubernetes namespace driver no longer reads a `SelfSubjectAccessReview` that answers
  `allowed: false` with a `status.evaluationError`, and no `denied: true`, as a denial. A bare exec
  refusal names any verb an earlier review denied, then says that this review does not decide the
  refused verb and quotes the API's evaluation error, bearer token cleared and bounded to 300
  characters (design 34 § 7.1).
- Two snapshot calls that overlap in the Kubernetes namespace driver no longer publish an older
  probe's snapshot, generation and node over a newer one; the snapshot is computed and published
  under one lock.
- The `pod` adapter's sweep again removes a `NetworkPolicy` written after its create once a watch
  replay from the policy's own `resourceVersion` shows its run's container terminated; a replay
  that ends in a `BOOKMARK` alone still keeps it (design 28).
- A `NetworkPolicy` the `pod` adapter keeps because it was written after its create logs one
  `warn` that names the write, and the `info` line every open sweep logged for every written policy
  is gone.
- An egress aperture install whose forwarder dies before its report is refused at once, even when
  a child that another thread forked during the install still holds the report socket: the
  installer waits on the forwarder's pidfd beside the socket. A pidfd that cannot be opened refuses
  the install with `exec.aperture-install-failed`.

## [0.19.0] — 2026-11-01

The wire, the contract bundle (`substrate-wire/0.26.0`) and every published route are unchanged.
The Kubernetes namespace driver names the verb behind a bare exec refusal and refuses an exec
whose keeper is on a node its probe did not observe; an egress aperture's listener is held only by
its forwarder, and the `pod` adapter keeps a `NetworkPolicy` written after its create.

### Changed

- The Kubernetes namespace driver names the verb behind a bare 403 exec refusal. When the API
  refuses the `pods/exec` handshake with no reason after `is forbidden:`, the driver asks a
  `SelfSubjectAccessReview` for `pods/exec` `create` and `get` on the keeper, at most two extra
  API calls within 5 s. It appends the verb the review denies, or says that the review did not
  decide; a refused or failed review keeps the API's answer and names the verb unknown. The
  handshake still ends at once, and no Role gains a rule (design 34 § 6.1 step 7, § 7.1).
- The ESS pin moves from 0.77.0 to 0.80.0.

### Fixed

- The Kubernetes namespace driver refuses an exec start with `exec.sandbox-unavailable` (501),
  before it creates any Pod, when the workspace keeper is on a node other than the one its latest
  capability probe observed. The node is read after the start's policy re-read, so a probe
  published elsewhere in the meantime also refuses it. A probe whose keeper node could not be read
  proves no run fact. The snapshot's facts and the wire are unchanged.
- An egress aperture's listener is no longer held by the installing daemon: the forwarder makes
  its own and keeps it, so a process forked during an install cannot keep a dead forwarder's
  aperture accepting connections from inside.
- The `pod` adapter's sweep no longer removes a `NetworkPolicy` as "Pod never created" when the
  policy's `managedFields` show a write after its create (a second entry, or the one entry later
  than `creationTimestamp`); it keeps the policy and logs it. A policy unchanged since its create,
  or listed without `managedFields`, is swept as before.

## [0.18.1] — 2026-11-01

Fixes only; the wire, the contract bundle (`substrate-wire/0.26.0`) and every published route are
unchanged. The `pod` adapter now sweeps a `NetworkPolicy` whose Pod was never created, and the
Kubernetes namespace driver's probe says why each fact it withholds was not proved.

### Fixed

- Every fact the Kubernetes namespace driver's probe withholds is logged at `warn` as
  "`<fact>` was not proved: `<reason>`", and a failed call keeps its own reason code: a store
  write that fails while the probe creates its PVC or keeper refuses the probe with
  `state.store-failed`, not `kubernetes.api-failed`, a refused `pods get` while the probe waits
  ends its run at once with `kubernetes.api-failed` and the API's answer, and the probe's
  removal warnings carry the API's answer (`cannot <verb> resource "<resource>"`).
- An exec end the Kubernetes namespace driver decides after an API call no longer panics, or
  overwrites the end, when a concurrent observation already ended the exec; the end recorded
  first stands.
- The `pod` adapter's open and deferred sweeps remove an old owned `NetworkPolicy` whose run's
  Pod was never created, once a watch replay from the policy's `resourceVersion` ends in a
  `BOOKMARK` before any event of the run's Pod; a replay that does not end in one (410, an
  `ERROR` event, a stream that ends or a silent one) still keeps the policy.
- A Role-verb case of `cargo xtask namespace-lane observe` passes on the daemon's log only once
  the first probe has finished and a `WARN` line carries the API's answer refusing that verb
  (`cannot <verb> resource "<resource>"`); a reason code or a "was not proved" line alone,
  or another resource's refusal, no longer passes it.
- A `pods/exec` upgrade the Kubernetes API refuses keeps the API's `Status.message` when the
  refusal's body arrives after its head (by `Content-Length` or chunked), and the namespace
  driver's executor handshake ends at once on a 401 or 403 with
  `kubernetes.executor-handshake-failed` and the API's answer (`cannot create resource
  "pods/exec"`) instead of retrying until its 60 s bound; every other answer is still retried.
  `cargo xtask namespace-lane observe` keeps the daemon logs of a failed case under
  `target/namespace-lane/daemon-logs/` and names them in the case's failure.
- The `cargo xtask namespace-lane observe` case "Role without pods/exec create" also passes on
  the API's bare refusal of the exec: a `kubernetes.executor-handshake-failed` line whose
  `exec answered 403` names the probe's keeper Pod and gives no reason, which is how the API
  refuses that verb; every other Role-verb case still needs the API's `cannot <verb> resource`
  answer.
- `cargo test -p xtask` no longer fails a chart-lane test with `Text file busy (os error 26)`: a
  child process writes each stand-in script, so no child another test forks meanwhile inherits it
  open for writing.

## [0.18.0] — 2026-10-31

The wire states what a confinement adapter proves, never its name (design 30, ADR 0048), and the
Kubernetes namespace driver admits an exec start on the confinement its probe observed. Exec is
admitted only on a cluster whose network plugin denies the probe's egress attempts inside the Pod
(`EPERM` or `EACCES`). A plugin that drops denied packets silently,
kind's among them, leaves `confinement.no-egress` absent, and exec stays refused
`exec.sandbox-unavailable` as in 0.17.0.

### Added

- Development contract bundle `substrate-wire/0.26.0` (design 30, ADR 0048), now advertised by the
  daemon, the Rust SDK and the conformance runner. It adds no route. A capability snapshot may
  state one optional fact per confinement family (`confinement.family.process-run` to
  `confinement.family.audit`) and per mechanism-neutral property (`confinement.whole-tree-kill`
  and six more), each `true` or absent. Both starts accept an optional closed `sandbox.requires`
  that names families and properties, and two refusals are published at 501 with a vector each:
  `confinement.family-unserved` and `confinement.fact-unserved`. `substrate-wire` exports
  `ConfinementFamily`, `ConfinementProperty`, `ConfinementRequires`,
  `validate_confinement_requires` and `confinement_requires_refusal`.
- The host daemon publishes the `linux` adapter's family and property facts, each derived from a
  proof it already makes: `audit` always, `workspace` with guarded workspace I/O, and with the exec
  floor `process-run`, `process-watch`, `output-read`, `wait`, `limits`, `filesystem-view` (with
  read-only roots and files), `network-egress` (with a declared aperture), `whole-tree-kill`,
  `ipc-socket-allowlist` and `ipc-signals-contained`. It never publishes `network-ingress`. The
  capability snapshot digest now binds the adapter, so the host's snapshot id changes once.
- Exec and session starts check `sandbox.requires`. A requirement outside the schema (an empty
  object or list, a repeated or unknown name, a `null` list) is `request.schema-invalid` (422)
  with the other request-shape checks, before `exec.capability-stale`. After the stale check, the
  first unserved family is `confinement.family-unserved` (501) and the first unproved property
  `confinement.fact-unserved` (501), each recorded as refused before dispatch and before any
  field-specific check. The host driver checks `requires` at the same two points, so it names
  the same refusal the daemon does; for that its stale check now also precedes read-only roots,
  read-only files, workspace access and secret slots, as the daemon's does. An admitted run's
  applied record echoes `requires` on both drivers. A start without `requires` is unchanged.
- `Machine::served_families` and `Machine::proved_properties` in the Rust SDK, which also
  re-exports `ConfinementFamily`, `ConfinementProperty` and `ConfinementRequires`.
- `/metrics` on the operational listener names the two new refusal codes and, on a host daemon
  only, `substrate_adapter_info{adapter="linux"} 1` (ADR 0048 D7): the operator sees the adapter
  name, the API never does. A `--driver kubernetes` daemon opens no adapter and has no such series.
  Each scrape holds at most 585 samples.
- The runtime vectors check the published facts and the `requires` refusals: the portable lane
  counts 124 cases and the delegated lane 189.
- The namespace driver's probe observes confinement (design 34 § 6.2). Its probe Pod now mounts
  the probe's volume writable and carries one environment variable, `SUBSTRATE_PROBE_TARGETS`.
  `probe-child` forks a grandchild that rewrites `substrate-probe-heartbeat` in the volume every
  100 ms, and makes three egress attempts of at most 3 s each: TCP to the Kubernetes Service host
  the keeper's environment states, port 443; a DNS query to `/etc/resolv.conf`'s first
  nameserver; TCP to `egress_probe_address`. Each probe run takes about 5 s longer. The snapshot
  then states the seven families `confinement.family.process-run`, `.process-watch`,
  `.output-read`, `.wait`, `.workspace`, `.limits` and `.audit` when the Pod ended with its
  frames, its applied bounds and an exit record that agrees with the API;
  `confinement.whole-tree-kill` when the keeper sees the heartbeat unchanged for 2 s after the
  container shows `terminated`; and `confinement.no-egress` when all three attempts were denied
  inside the Pod (`EPERM`, `EACCES`) and no NetworkPolicy in the bound set other than the
  default-deny one has an egress rule. A timed-out attempt never counts: on a kind cluster whose
  egress was observed open, one probe timed out all three attempts while another reached them. A
  no-route attempt (`ENETUNREACH`, `EHOSTUNREACH`) never counts either: a remote router or an
  address of the wrong family answers the same.
  Any egress-allowing policy withholds the fact, whichever Pods it selects. Each lapses with the
  proof. It never states the four Linux `exec.*` facts.

### Changed

- A namespace-driver daemon admits an exec start when its snapshot states
  `confinement.family.process-run`, `.wait`, `.output-read` and `.limits`,
  `confinement.whole-tree-kill` and `confinement.no-egress` (design 34 § 6.4). Only a network
  plugin that denies the probe's attempts inside the Pod (`EPERM`, `EACCES`) yields
  `confinement.no-egress`. On a plugin
  that does not enforce the NetworkPolicy, or drops denied packets silently (kind's default plugin
  either way), the fact stays absent and every exec start is still `exec.sandbox-unavailable`
  (501), as in 0.17.0. Inferred, not verified: kind's plugin may enforce NetworkPolicy only after
  a Pod's first moments. The host driver never states `confinement.no-egress` and admits as
  before.
- `AppliedConfinement.cgroup` is `Option<String>` and is optional in the bundle, present whenever
  the adapter applied a cgroup; the host driver applies one to every run, so its records keep their
  bytes. The applied record gains an optional `requires` echo. A crate that constructs or
  exhaustively destructures the Rust type `AppliedConfinement` (loom does, in
  `loom-intake-slice/src/confinement.rs`) must adapt when its substrate pin moves, even though it
  uses the host API in process.

### Fixed

- When the namespace driver's probe Pod run proves nothing, its `warn` says why: the reason code
  `kubernetes.api-failed` when the API refused or lost a call the run needed (a Role without
  `pods/log` `get` among them), the code the probe Pod's create failed with (such as
  `state.store-failed`), and one line per run fact, "`<fact>` was not proved". Before, the
  one warning named neither, and the run's facts went absent without a stated reason.

## [0.17.0] — 2026-10-31

Shared clean-room conformance arrives: design 31's remote runner certifies a deployed endpoint from
outside it, and the Kubernetes namespace lane runs it as step 4. The namespace driver still refuses
every exec start `exec.sandbox-unavailable`; admitting one needs design 30's neutral confinement
families, which wait on an operator decision.

### Added

- `b10x-substrate-conformance`, design 31's clean-room runner: it certifies one deployed endpoint
  over HTTPS and WSS from outside it, pinned to `substrate-wire/0.25.0`, and writes `report.json`
  with `report.json.sha256` under a closed schema (exit 0 passed, 1 failed, 2 invalid input, 3
  harness failure, 4 incomplete). Build it with
  `cargo build --release --locked -p b10x-substrate-conformance`; `cargo xtask check-packages`
  holds that this build links no daemon, host driver or store. Guide: *Remote conformance*. No
  release artifact (design 31 Q3).
- The runner checks its input before the first request: `out-uncreatable` (the `--out` directory
  is created at the start and removed again when the run stops without a report),
  `token-command-unusable` and `restart-hook-unusable` (the program is not an absolute path to an
  executable file) are exit 2 with no report. Its token command and restart hook start with only
  the standard streams open.
- Exit 3 (harness failure, no report) names `deadline-exceeded` (the handshake, the connect and the
  final machine read run under `--deadline`), `token-fd-poisoned` (an exchange on `--token-fd`
  timed out or answered an over-long line; every later fetch fails) and `report-outside-schema`
  (the report is checked against its own schema before it is written). A chunk size or
  `content-length` beyond the response bound is a malformed answer.
- Cases fail by name instead of reading without bound: `events-page-shrank`,
  `status-unrepresentable`, `session-output-exceeded` (64 KiB of session output). An endpoint whose
  first `/v1/machine` body does not decode is exit 1 with a report: the failed case
  `machine.envelope-decodes` (`envelope-undecodable`) and `capability_snapshot: null`.
- The runner settles a destroy the endpoint leaves to reconciliation, as the namespace driver does
  while the keeper Pod terminates: a retriable `operation.outcome-unknown` is read through
  `GET /v1/ops/{op}` until terminal (design 01 § 6), and the closing cleanup waits out a
  `destroying` workspace instead of destroying it again. After the restart hook it selects the
  restart and cleanup cases on a machine snapshot read once `/readyz` answers.
- The namespace lane's step 4 runs the runner against the `--driver kubernetes` daemon with a
  crash restart hook, and the chart lane's hosted scenarios gain "clean-room runner" against
  ordinal 0, with the report uploaded as the `clean-room-report` artifact. Step 4 counts a daemon
  restart only when the exit was the SIGKILL its restart hook sent; any other daemon exit stops the
  runner and fails the step (`daemon-exit-not-caused-by-hook`), and no exit at all is
  `hook-caused-no-exit`. Both lanes refuse a report or runner output that holds the credential,
  its body or the token prefix, and delete the report, its digest and the runner's log before
  failing, so the `clean-room-report` artifact never carries them. Step 4 waits for the TLS
  daemon by its `/readyz`, and, whatever the runner's verdict, destroys every workspace the
  runner's subject still holds and waits until the lane deployment owns no Pod or claim, so steps
  5 and 6 start under the namespace quota.
- The operational listener of a daemon running `--driver kubernetes` serves
  `substrate_kubernetes_collisions_total`, a counter with no labels: the objects the driver met
  under a name it would use and did not create, each left untouched (design 34 § 4, the one
  addition it makes to ADR 0045's catalogue). Each object is counted once, keyed on its kind, name
  and uid, however often a provisional loop or a read meets it again; the driver remembers 4096
  such objects, and past that a new one is counted every time it is met, so the series can
  overcount but never misses an object. A foreign Pod met under an exec Pod's name at start is
  counted too. Its scrape carries at most 583 samples. A host daemon publishes no such series and
  its scrape is unchanged at 582. The driver port gains `Driver::backend_collisions`, `None` by
  default.

### Changed

- Changed contract: the report schema `remote-conformance-report.v1` differs from the one design 31
  published before this release. `capability_snapshot` and each snapshot read may be `null`; a
  snapshot read records only a `sha256:` digest and an RFC 3339 time; `not_covered` also lists
  every pinned registry operation no case names (`{"operation": …}`); a word (driver, driver
  version) is at most 32 characters of `[0-9A-Za-z.+-]` starting alphanumeric, so it no longer
  admits `_`. A driver version outside that fails `machine.envelope-decodes` with
  `driver-version-unrepresentable`. A consumer that parsed reports against design 31's table must
  accept `null` there.
- Pinned ESS 0.77.0 across every specification and the CI gate (`ESS_VERSION` and `ESS_SHA256` in
  `.github/workflows/gate.yml`); `cargo xtask check-ess` passes with unchanged scenario counts.

### Fixed

- A Pod removal no longer treats a 409 on its uid-preconditioned delete as the Pod gone: it reads
  the name, and retries while the Pod it read is still there. The Status of the 409 does not
  decide, because an admission webhook sets its own.
- Kubernetes driver: an exec Pod still holding its bound uid 60 s or more after the driver's
  deletion was accepted ends the exec `unknown`, not `running`, even when that read already shows
  the container terminated, so the end no longer depends on when the exec is first observed; the
  garbage round keeps deleting it (design 28). A `kill` or `term` whose delete answer was lost
  starts the same bound at the first read that shows the Pod's `deletionTimestamp`; before, such
  an exec stayed `running` when no garbage round ran.

## [0.16.1] — 2026-10-29

Published by [release run 40949928365](https://github.com/beyond10x/substrate/actions/runs/40949928365)
(attempt 2) for tag `0.16.1` at commit `f2fd606b88a0b778970e8babe9a96eb600cd57b2`. All four images,
the chart and the binaries' `SHA256SUMS` were keyless-signed and verified against
`release.yml@refs/tags/0.16.1` by the release workflow, and each digest resolved anonymously:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.16.1` at `sha256:ab798921666cbbbcdbcc36da132b106dfcd7ee03bb7b0b5adcf7edbddc61ae88`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.25.0` at `sha256:6f31a62628ae3e084134f4fe47900eaf2fc1932ced61c54ca9498f39b9c7e322`, first published by this release.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.16.1` at `sha256:77342f97515579f1c5b12c9aa4b6429d9e23d0dd9fbce97932ac34cb6346959d`, development-only.
- Executor image: `ghcr.io/beyond10x/b10x-substrate-executor:0.16.1` at `sha256:e3ed53485640dc759760dd47eb08ec0eb9eea895aa8bcd630f60e5087ab6729e`, first published by this release.
- Chart: `oci://ghcr.io/beyond10x/charts/b10x-substrate` `0.16.1` at `sha256:23b9f96f5fbfb5f3c4091f32f6d7c0da52a657fbcb185a25c5d2a7d7883f03a0`.
- Binaries: `substrate-daemon-0.16.1-x86_64-unknown-linux-gnu.tar.gz` and `b10x-substrate-0.16.1-x86_64-unknown-linux-gnu.tar.gz`, listed in `SHA256SUMS` (`sha256:a5b3170fad432678b1da5f451145dc834d09e64b8c4d59ff6a16c3ba27aa49fc`) and signed in `SHA256SUMS.sigstore.json`.
- The tag records `Confinement-lane:` 182, `Quota-lane:` 7, `Chart-lane:` 4 and `Namespace-lane:` 8, each at `f2fd606b`.

Tag `0.16.0` points at commit `541cf55eb3efa7977aad6721f697668d1f029c28` and was not published.
`release.yml` releases only a commit whose `gate.yml` run concluded `success`, and `main`'s gate on
that commit ([run 40911403183](https://github.com/beyond10x/substrate/actions/runs/40911403183))
failed `cargo xtask check-advisories` on RUSTSEC-2026-0418, which was published after the pull
request's gate passed and before `main`'s ran. Release tags are write-once, so `0.16.0` cannot be
moved. 0.16.1 is the first published release of everything listed under 0.16.0.

That includes the Kubernetes namespace driver of design 34 and ADR 0047, as a development profile.
Exec on a cluster is unverified, and every exec start on the driver is refused
`exec.sandbox-unavailable`. Shared clean-room conformance follows in the next release: the
namespace lane reports its step 4 absent until `story:remote-clean-room-conformance` lands.

### Security

- `libz-sys` is 1.1.31, taking the fix for
  [RUSTSEC-2026-0418](https://rustsec.org/advisories/RUSTSEC-2026-0418.html); it reaches the
  workspace through `curl-sys` and `libgit2-sys` under `substrate-host`.
  `THIRD_PARTY_LICENSES.html` is regenerated for that revision. The advisory's build script prints
  the build environment only when compiled with `cc` 1.6.0 or later. `Cargo.lock` held `cc` 1.4.4
  at `0.16.0`, in every revision of it on `main` since 2026-09-25, and still does, so this
  workspace's locked builds did not print it.

## [0.16.0] — 2026-10-29

### Added

- The host execution AppArmor profile `substrate-host-exec-v2`
  (`deploy/apparmor/substrate-host-execution-v2`): `v1`'s rules with `noatime` and `nodiratime`
  added to the `remount options in (…) /**` set, no comment lines, and nothing else changed. Bubblewrap keeps a
  source mount's `noatime` when it remounts a bind read-only. `v1` refuses that remount, so on a
  node whose filesystems are mounted `noatime` the confinement probe failed and the daemon
  published no `exec.*` fact. A test checks every remount flag combination against both
  policies: `v2` refuses everything `v1` refuses except a remount that adds `noatime` or
  `nodiratime`.
- Development contract bundle `substrate-wire/0.25.0` (design 34 § 11, ADR 0047), now advertised
  by the daemon and the Rust SDK. It adds no route: a capability snapshot's `driver` may be
  `kubernetes`, a driver may publish the optional fact `confinement.no-egress`, and three refusals
  are published at 501 with a vector each: `exec.inline-capsule-unserved`, `exec.signal-unserved`
  and `workspace.adopt-unserved`. The host daemon's answers do not change.
- The release publishes the executor image `ghcr.io/beyond10x/b10x-substrate-executor:<version>`
  from the Dockerfile's `executor` target (design 34 § 10.4): write-once, pushed only after its
  `version` handshake names this release and the tagged commit and its executable is static,
  keyless-signed, verified with the tagged workflow identity and read back anonymously before the
  GitHub release is announced, with its digest beside the others. The release also refuses a tag
  without a `Namespace-lane: <sha> <observation-count> <RFC 3339 UTC>` record for the tagged commit,
  counted from `OBSERVATIONS` in `xtask/src/namespace_lane.rs` (D182), and a tag whose commit has
  no successful `namespace-lane.yml` run.
- The Kubernetes namespace driver (design 34, ADR 0047): `substrate-daemon --driver kubernetes
  --kubernetes-config <file>` serves workspaces as a PersistentVolumeClaim with a keeper Pod, every
  file route through the executor over `pods/exec`, and each exec as one Pod, in one namespace the
  driver claims with a Lease. The file is a self-contained JSON kubeconfig with the context
  extension `b10x-substrate/namespace-driver`; nothing else is read, no ambient kubeconfig and no
  in-cluster account. A file that does not load stops startup with `kubernetes.config-invalid`, and
  host-only flags are refused (`config.driver-conflict`). A cluster check that fails leaves every
  driver fact absent while the daemon serves; each failure's code is logged. `/readyz` reads the
  snapshot taken after the first probe, or when the cluster check fails for a reason a retry cannot
  clear; a held Lease is retried. The driver's Role needs `get` and `create` on `pods/exec`,
  because the API server authorizes the exec WebSocket as
  `get`, and `get` and `list` on `networkpolicies`. A ResourceQuota refusal is `workspace.capacity`
  or `exec.capacity` (429). `workspace.adopt` is refused `workspace.adopt-unserved` before any name
  is looked up, and the `INT` signal `exec.signal-unserved`, both 501. After a restart a running exec reads `unknown` and its Pod is deleted. The
  probe never proves the four Linux confinement facts or `confinement.no-egress`, so every exec
  start on this driver is refused `exec.sandbox-unavailable` in this release. The deployment guide
  has its section.
  - **Limits.** The driver is a development profile. Exec on a cluster is unverified: on the kind
    lane a Pod under the default-deny policy still reached the API server (design 34 § 10.3 O3), so
    no enforced egress denial was observed and `confinement.no-egress` stays absent. Shared
    clean-room conformance follows in the next release: the namespace lane reports its step 4
    absent until `story:remote-clean-room-conformance` lands. Only empty workspaces are served; a
    storage quota is `workspace.storage-quota-unserved` and any other source
    `workspace.source-unserved`, both 501.
- `cargo xtask namespace-lane check` holds the namespace lane's rendered objects to their goldens
  and its Role to ADR 0047 decision 3, run by the new `namespace-lane.yml` workflow;
  `cargo xtask namespace-lane observe` runs design 34 § 10.3's observations on a kind cluster of its
  own on a workstation and prints the `Namespace-lane:` record a release requires.
- `cargo xtask chart-lane cluster --node-profiles --image <ref> --node-image <ref>` runs the four
  execution-enabled scenarios the hosted chart lane reports absent, on a one-worker kind cluster
  built from `fixtures/chart-lab/Dockerfile` on a host whose kernel enables AppArmor, and prints
  `Chart-lane: <sha> <scenario-count> <RFC 3339 UTC>` only when every scenario passed at a clean,
  unmoved `HEAD` with an image carrying that revision. A release that publishes the chart now
  refuses a tag without that record for the tagged commit, counted from `SCENARIOS` in
  `xtask/src/chart_cluster.rs`.

### Changed

- `/metrics` on the operational listener holds at most 582 samples (was 579): the refusal counter
  gains the three codes of bundle `0.25.0`. The 471 samples without it are unchanged.

- The specification and CI use ESS 0.76.0 (was 0.75.0); the suites and CLI package regenerate unchanged, and the four generated type files differ only in their generator header, the workspace types also in their schema projection digest (the root name now publishes its length bound).
- `execution.appArmorProfile` in the chart, and `--apparmor-profile` on
  `substrate-container-profiles` and `substrate-container-exec`, default to
  `substrate-host-exec-v2`. They accept `substrate-host-exec-v1`, `substrate-host-exec-v2` and
  either followed by `-<suffix>`. `v1` stays byte for byte as released since `0.10.0` and is
  still installed and checked when named.
- **Upgrade: the default profile is now `v2`, and nodes must load it.** Every pool node needs
  `substrate-host-exec-v2` loaded before the daemon restarts under it: with
  `nodeProfiles.enabled` the installer DaemonSet loads it during `helm upgrade`; with it disabled,
  load it on each node by hand. The daemon image must carry the `v2` policy file
  (`/usr/share/substrate/apparmor/substrate-host-execution-v2`), as images from this release do.
  Setting `execution.appArmorProfile: substrate-host-exec-v1` keeps the old behaviour. The chart
  does not refuse the upgrade; its install notes say the same. The installer removes nothing, so
  a loaded `v1` stays loaded.
- `cargo xtask chart-lane cluster --node-profiles` names its profile
  `substrate-host-exec-v2-lane-<ulid>`.
- `cargo xtask chart-lane cluster` deletes its kind cluster only once `kind create` succeeded, so
  a create refused for a name another run holds deletes nothing. SIGINT or SIGTERM stops the
  running command and runs the same cleanup (the cluster's deletion and, with `--node-profiles`,
  the removal of the run's own profile) before it exits non-zero; a second signal exits at once.
  The run prints the exact removal commands when it creates each, and the refusal of a name
  already taken names `kind delete cluster --name <name>`.
- `cargo xtask chart-lane cluster --node-profiles` installs the chart and compares the seccomp
  profile as the recorded commit holds them, extracted with `git archive` like the chart-lab
  recipe, not from the working tree. A failed `helm uninstall` is a removal failure. A run that
  passed every scenario but is no record still exits 0 and ends its standard error with
  `not a release record`. It refuses a chart-lab recipe with a second `FROM` in any case, indented
  or tab-separated, and a lane source holding a carriage return, whose `SCENARIOS` the release
  workflow's awk would count differently.
- `helm template` and `helm lint` in both chart lanes run with an empty kubeconfig of their own
  and without the ambient `HELM_KUBE*` overrides.
- **Upgrade: the state store upgrade is one-way.** Opening a store adds the `backend_objects`
  table (design 34) and stamps it schema version 2. Substrate `0.15.x` and earlier refuse a
  store stamped 2 at open with `NewerSchema` and do not start on it. If you may roll back, back
  up the state directory before upgrading.

### Fixed

- The host confinement probe binds its sentinel socket on a path that fits `sun_path`. Under a
  long `TMPDIR` the path exceeded it, so the probe answered false and the daemon published no
  `exec.*` fact for a reason unrelated to the host. It now tries a fresh private directory under
  `TMPDIR`, then `XDG_RUNTIME_DIR`, then binds through `/proc/self/fd`; when none fits, the log
  names each path's length and the limit.
- The `pod` confinement adapter's Pod removal never deletes a same-named replacement. Once it has
  read the Pod's uid, every delete carries that uid as a precondition, and a 409 or a read showing
  another uid ends the removal as the original Pod gone, without deleting the other object.

## [0.15.0] — 2026-10-29

Published by the protected-`main` recovery dispatch [release run 40813559560](https://github.com/beyond10x/substrate/actions/runs/40813559560)
for tag `0.15.0` at commit `07396286008969512a8ce66a25a5f1e228bd27af`, after the tag-push run failed.
All three images, the chart and the binaries' `SHA256SUMS` were keyless-signed and verified against
`release.yml@refs/heads/main` by the release workflow, and each digest resolved anonymously:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.15.0` at `sha256:9bc33712eba8e359f08effba22162eef2c7b5f78e39bf4c8ebd66fea6ba139ba`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.24.0` at `sha256:3623da7d342a2d6ce4623fa4b7b1910a7c47ca9a33b4056295cb2ab758f8be53`, first published by this release.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.15.0` at `sha256:7b1b0bf9aa5400a9643c33e66cb39fee7ddc1783491827e23cd892889c486555`, development-only.
- Chart: `oci://ghcr.io/beyond10x/charts/b10x-substrate` `0.15.0` at `sha256:dd1d06e105bdd99fa1b628d8b1f7796a05f894002b39899fca14fdf772c8e2b1`.
- Binaries: `substrate-daemon-0.15.0-x86_64-unknown-linux-gnu.tar.gz` and `b10x-substrate-0.15.0-x86_64-unknown-linux-gnu.tar.gz`, listed in `SHA256SUMS` (`sha256:d19863a2c0f67e8def08243ac1d4d297f4de209650778b918d759d7077452aa2`) and signed in `SHA256SUMS.sigstore.json`.

### Added

- Host processes publish their lifecycle and stream it (ADR 0036 S12, contract bundle `0.24.0`).
  Each transition (`process.started`, `process.lease-renewed`, `process.lease-expired`,
  `process.timed-out`, `process.stopped`, `process.exited`, `process.vanished`) is an event of the
  existing event log with `resource_kind: process` and the operation that caused it. The new
  WebSocket `GET /v1/processes/{process_id}/events`, on the same socket and posture as the other
  process routes, sends one record's events and its log lines in one order, each item with a
  resumable cursor, a `gap` item for log bytes the bound discarded before the reader reached them,
  and one `ended` item after the record's end, after which it closes; a stream of an ended record
  replays what the event log and the log still hold and closes; a stream opened without a cursor
  is never refused for what retention removed. No line is sent before `process.started` while the
  record is starting. Lines are read from the log file, never from the program's pipes, so a
  slow reader never blocks the program, and they never enter the event log; an idle stream reads
  the store at most once a second. A ninth concurrent stream of one record, a subject's 513th over
  all its records, live or ended, or a deployment's 513th is `process.events-readers-exceeded`
  (429, retriable). The cursor names its record; one of another record, or outside the published
  pattern, is `event.cursor-invalid`, and every cursor the daemon cannot honour is refused before
  the upgrade with the event log's codes. The Rust SDK gains `Client::process_events` and
  `ProcessEventStream`.
- An operational listener for probes and scraping (ADR 0045). It adds no wire route and leaves the
  contract bundle unchanged.
  - **Flags:** `--ops-listen <address:port>` (`SUBSTRATE_OPS_LISTEN`) turns it on; it is off by
    default. Startup refuses a zero port, an address a control listener uses (in any spelling,
    IPv4-mapped included) or an `--ops-require-fact` name that is not a capability fact, with
    `ops.listener-config-invalid`.
  - **Transport:** plaintext and unauthenticated. It never reads an `Authorization` header or a
    body and never upgrades. It allows at most 8 connections, at most 4 from one source address, a
    2-second request-head deadline and one exchange per connection. It answers `GET` on `/livez`, `/readyz` and `/metrics`; anything
    else gets `404` with an empty body.
  - **`/livez`:** `200 ok` while both maintenance tasks run.
  - **`/readyz`:** `200`, or `503` otherwise, with one `ok` or `failed` line each for four checks:
    - `store`: one read-only statement answers within 1 s;
    - `schema`: the database's schema version matches the binary's. The store now stamps it at
      open as SQLite `user_version` 1. A database stamped higher, by a newer binary, is refused
      at open and keeps its stamp, so the daemon does not start on it;
    - `maintenance`: each task completed a round within 5 s;
    - `driver`: the startup snapshot publishes every `--ops-require-fact <fact>`
      (`SUBSTRATE_OPS_REQUIRE_FACT`, repeatable).

    It never calls Identity and answers `503` once shutdown begins, before any listener closes.
  - **`/metrics`:** a fixed OpenMetrics catalogue. Labels are closed sets only, and a scrape holds
    at most 579 samples, 471 without the refusal counter. Every histogram has 11 buckets from
    5 ms to 10 s. The metrics:
    - `substrate_build_info{version,contract_bundle}`, `substrate_ready{check}`;
    - `substrate_http_requests_total{listener,family,outcome}`,
      `substrate_http_request_duration_seconds{listener,family}`;
    - `substrate_refusals_total{code}`, one count per failure answer; a code the wire crate does
      not name, or a failure answer with no code (a `405`, the development listener's `401`), is
      counted as `other`;
    - `substrate_dispatch_total{family,outcome}`, `substrate_dispatch_duration_seconds{family}`;
    - `substrate_connections_open{listener}`, `substrate_connections_limit{listener}`,
      `substrate_connections_rejected_total{listener}`;
    - `substrate_output_stalls_total`;
    - `substrate_maintenance_rounds_total{task}`,
      `substrate_maintenance_round_duration_seconds{task}`,
      `substrate_maintenance_last_round_timestamp_seconds{task}`;
    - `substrate_hosted_admissions_total{result}`,
      `substrate_hosted_resolution_duration_seconds`;
    - `process_cpu_seconds_total`, `process_resident_memory_bytes`, `process_open_fds`,
      `process_max_fds`, `process_start_time_seconds`.
- A Helm chart for the node-bound Kubernetes serving profile (ADR 0046), `deploy/helm/substrate`,
  named `b10x-substrate`. It adds no wire route and leaves the contract bundle unchanged.
  - **Shape:** a StatefulSet behind one headless Service, one daemon per node of a labelled and
    tainted pool, and one retained `ReadWriteOnce` ledger claim per ordinal. `--deployment` is the
    pod name. The probes use the operational listener.
  - **Trust:** TLS and Identity admission only. Init containers copy the certificate, key and
    Identity trust roots into memory-backed volumes, owner-only. The certificate names each pod's
    host and never the Service; the chart publishes those names in `<release>-certificate-names`.
    The ServiceAccount mounts no token and has no Role.
  - **Network:** a default-deny NetworkPolicy. Egress goes only to DNS and to the declared Identity,
    Git source and aperture ranges.
  - **Refusals:** a closed `values.schema.json` and template checks refuse a privileged container,
    host namespaces and host paths, the development TCP listener, a cgroup root, host roots,
    project quotas without execution or a quota-capable class, pod annotations that select an
    AppArmor or seccomp profile, and egress to any prefix length 0 unless admitted. Every value
    the templates interpolate is quoted, so a value rendered with the schema skipped cannot add a
    key.
  - **Execution:** `execution.enabled` starts design 25's bootstrap with its five capabilities and
    the node's Localhost seccomp and AppArmor profiles; `nodeProfiles.enabled` installs those with
    a DaemonSet in a separate namespace.
  - **Lane:** `cargo xtask chart-lane static` renders and lints the chart and holds every rendering
    to ADR 0046. `cargo xtask chart-lane cluster` runs install, rolling upgrade, egress, Pod
    Security and uninstall scenarios on kind, and reports the four execution-enabled scenarios it
    cannot run there absent, by name. `.github/workflows/chart-lane.yml` runs both on every push
    to `main` and on pull requests that touch the chart or what the daemon image is built from.
  - **Release:** `release.yml` refuses a tag without a successful chart-lane run for its commit,
    counting only a push to `main` or a dispatch in this repository, and refuses an existing chart
    tag before it publishes anything. It packages the chart reproducibly with
    `cargo xtask package-chart`, pinning the daemon digest it just pushed, before the registry
    login, pushes it once to `oci://ghcr.io/beyond10x/charts/b10x-substrate`, signs it keylessly,
    attests its build provenance, verifies both and reads it back anonymously before announcing.
    A recovery reuses an existing chart only when its chart layer is the local package byte for
    byte. The release notes list the scenarios the chart lane reported absent.
  - The gate preflight now also counts only a push to `main` or a dispatch in this repository.
- A confinement adapter run can read a piped standard input (design 32). A profile asks for it
  with `StdinMode::Piped { limit_bytes }`, 1 to `MAX_STDIN_BYTES` (16 MiB, the daemon session's
  input bound), and requires the new fact `stdin_pipe`. The embedder writes with
  `ConfinementAdapter::write_stdin`, 1 to `STDIN_CHUNK_BYTES` (64 KiB) a call, one write in flight
  a run, and ends input with `close_stdin`; `run_with_stdin` writes a whole buffer, closes, waits
  and returns the output with the bytes the pipe took, and kills its run if it is dropped first.
  A cancelled write closes the pipe, so the child reads a prefix and then end of file, and from
  the run's observed end a write is `session.input-closed` while a pending one fails
  `session.write-failed`. The default, `StdinMode::Null`, is `/dev/null` as before. The trait's two
  new methods answer `session.not-pipe` by default, so an implementor outside the crate compiles
  unchanged. `local`, `linux`, `macos` and `systemd` around either prove `stdin_pipe`; `oci`
  proves it only on a runtime its lane pinned (Docker 29.7.2), and `pod` refuses `Piped` naming
  the fact.
- A confinement adapter run can deliver its output live while it runs (design 32). A profile asks
  for it with `OutputDelivery::Live { queued_chunks }`, 1 to `MAX_QUEUED_CHUNKS` (16), and
  requires the new fact `output_live`; the default, `OutputDelivery::Recorded`, is the recorded
  output as before. `ConfinementAdapter::read_output` returns the next `OutputEvent`: a `Chunk`
  with its stream and its offset in that stream's record, `Bounded` for a stream that reached its
  output bound, `Stalled` once, then `None` once both streams have ended, which a child that closes them
  while it keeps running reaches before the run ends. Live output needs `Head`
  retention on both streams: anything else is `confinement.live-output-retention-invalid` (422),
  and a queue outside 1 to 16 is `session.limit-unserved` (429), both at admission. When the queue
  stays full for one second the run is killed and `Stalled` follows the queued chunks;
  `output_stalled` reports it. A zero read timeout is `session.timeout-invalid`, a read that
  waited its timeout `session.read-timeout`, and a run whose output is recorded only
  `session.not-pipe`, the trait's default, so an implementor outside the crate compiles
  unchanged. `run_with_stdin` refuses a live profile `confinement.live-output-unread` before it
  starts anything. `local`, `macos`, `oci` and `systemd` around `local` prove `output_live`;
  `linux` and `systemd` around it prove it with the enforced isolation floor; `pod` refuses
  `Live` naming the fact.
- The host execution AppArmor profile name is a deployment parameter (design 33). The chart
  value `execution.appArmorProfile` (default `substrate-host-exec-v1`) and `--apparmor-profile`
  on `substrate-container-profiles` and `substrate-container-exec` accept `substrate-host-exec-v1`
  or `substrate-host-exec-v1-<suffix>`. The installer renders the unchanged policy under that
  name, renaming its declaration and its two self-peers, installs and loads it from
  `<name>.apparmor`, and refuses any source that is not those exact bytes. The bootstrap
  requires `<name> (enforce)`. The schema and the templates refuse any other name. With the
  value unset, the policy, the installer, the bootstrap check and `helm template` output are
  byte-identical to before.

### Security

- `pulldown-cmark` is 0.13.5, taking the fix for
  [RUSTSEC-2026-0414](https://rustsec.org/advisories/RUSTSEC-2026-0414.html); it is used only by
  `xtask`. `THIRD_PARTY_LICENSES.html` is regenerated for that revision.

### Changed

- The specification and CI use ESS 0.72.0 (was 0.70.0); the suites, wire types and CLI package regenerate unchanged apart from the generator header.
- The specification and CI use ESS 0.74.0 (was 0.72.0). The host-process suite gains the synthesized `AppendStreamEvent/unknown-process` scenario (92 synthesized, 27 refusals); the other suites, wire types and CLI package regenerate unchanged apart from the generator header.
- The specification and CI use ESS 0.75.0 (was 0.74.0); the suites, wire types and CLI package regenerate unchanged apart from the generator header.
- A `session.not-attachable` refusal now names which condition failed (state not `ready`, attachment not `available`, lease not `active`) and states the three observed values, for example "The pty session is not attachable: its state is not ready, its attachment is not available. Observed state exited, attachment consumed, lease active." Code, status, class and `retriable` are unchanged; only the free-text `error.message` differs, and no bundle changes. Under the hosted posture the attachment-authority mint, where a hosted client meets this refusal first, says the same.
- **Breaking (`substrate-host` public API, design 32):** the confinement `Fact` enum gains `StdinPipe`, so an exhaustive `match` on it breaks and a consumer on an older revision cannot deserialize an `AdapterFacts` or an audit record that names `stdin_pipe`.
- **Breaking (`substrate-host` public API, design 32):** `FACT_ORDER` changes type from `[Fact; 11]` to `[Fact; 12]`; code that names the array type or relies on its length breaks.
- **Breaking (`substrate-host` public API, design 32):** `ConfinementProfile` gains `stdin`, so a struct literal without `..ConfinementProfile::default()` and an exhaustive destructuring pattern break.
- **Breaking (`substrate-host` public API, design 32):** the confinement `Fact` enum gains `OutputLive`, so an exhaustive `match` on it breaks and a consumer on an older revision cannot deserialize an `AdapterFacts` or an audit record that names `output_live`.
- **Breaking (`substrate-host` public API, design 32):** `FACT_ORDER` changes type from `[Fact; 12]` to `[Fact; 13]`; code that names the array type or relies on its length breaks.
- **Breaking (`substrate-host` public API, design 32):** `ConfinementProfile` gains `output_delivery`, so a struct literal without `..ConfinementProfile::default()` and an exhaustive destructuring pattern break.

### Fixed

- A raw-pipe or pty session whose child exited after the driver answered the start and before the daemon recorded it no longer reads `ready` with attachment `available` over the dead child. The start keeps the recorded exit: the session reads `exited` with attachment `consumed`, its exec reads `exited`, and the start's result is that session.
- The lease sweeper no longer expires a lease issued while it runs: a just-started raw-pipe or pty session or exec is no longer killed, and a just-leased workspace no longer frozen. The lease sweeper judged each lease by a clock it had read before its store calls; a start that issued its lease from a later reading in between looked like a clock regression, which expires conservatively, so the sweeper killed the child and a freshly started session refused its first attach with `session.not-attachable` (state `expired`, attachment `consumed`, lease `expired`). The claim now reads the clock inside its own transaction. Seen once in 1,500 sequential pty start-and-attach rounds on a loaded host.
- Two concurrent renewals of one live session or exec lease no longer refuse the slower one `lease.expired` (409). A renewal judged the stored lease by a clock it had read before its store calls, so a renewal that committed a later issue in between made that reading look like a clock regression. Session and exec renewals now read the clock inside their own transaction and issue the renewed lease from that reading; workspace renewals read it under the workspace lock and were not affected.
- `pod`: a run read `Unknown` because its Pod's removal was not confirmed no longer gives up after two removal rounds; its task deletes and reads the Pod again, the pause doubling from 500 ms to 30 s, until the API confirms it gone, then removes its NetworkPolicy (design 28). Until then the run stays counted against the 128 tracked runs, so at that cap a start is refused `exec.tracking-capacity` rather than adding another removal task.
- `pod`: open removes a NetworkPolicy carrying the adapter's owner label, named for the run that label names, whose run's Pod no longer exists and which the API server created at least 90 s earlier (twice the 30 s API timeout plus 30 s), the policy a process that ended before its run's cleanup left behind. It reads the list in pages of 100, at most 64, each policy's metadata alone (`PartialObjectMetadataList`); a longer list, or a sweep the API refuses, does not open (`confinement.adapter-unserved`).
- `pod`: a policy open keeps, younger than 90 s or with its run's Pod present, no longer stays until the next open: the adapter checks it again every 2 s on a thread of its own, with one list of its owned Pods' metadata alone per round (a page of whole Pods of ten admitted runs, each up to 256 KiB of argv and 256 KiB of environment, would pass the 4 MiB page bound and fail every round), and deletes it once its Pod is gone and either the API showed that Pod before or the policy is 90 s old. The thread ends when nothing is kept or the adapter and its runs' tasks are gone.
- `pod`: after `Unknown` the task reads the Pod every 2 s between its backed-off deletions, so a policy follows its Pod within 2 s of the kubelet removing it, not at the next deletion up to 30 s later.
- `pod`: `start` reads the run's NetworkPolicy back once the Pod is stored, and the Pod carries an `ownerReference` to that policy (`controller: false`), so a Pod whose policy is gone is removed by the garbage collector; a policy not read back removes the Pod and refuses the start `confinement.pod-api-failed`.
- `pod`: a Pod that reads 404 no longer releases its run's NetworkPolicy by itself. A forced deletion, PodGC's after a node stopped answering or an operator's, removes a Pod while its container may still run. The run's task, the open sweep, the deferred sweep and an abandoned start now delete the policy only once the API shows the container terminated in a Pod whose `restartPolicy` reads `Never`, or the Pod deleted without ever being bound to a node: a read showed it, or a watch of the Pod from the last `resourceVersion` read, at first what the start's creates answered, replays it before the deletion, as the kubelet writes it before it removes a Pod. A run whose task is still asking counts against the tracked-run cap. A watch answered 410, one that shows nothing within 5 s, a deletion of a container not shown terminated, or no `resourceVersion` to watch from keeps the policy and reports the run `Unknown`; a `Failed` phase alone does not count, because PodGC sets it before a forced deletion. **Required RBAC change:** the adapter's Role needs `watch` on `pods` (now `create`, `get`, `list`, `watch`, `delete` on `pods` and `networkpolicies`, and `get` on `pods/log`); a deployment that pre-creates the Role must add it, or every run whose Pod goes before its container is read terminated keeps its policy and reads `Unknown`.
- The event log reads an `ev2` cursor by its published `event-cursor` pattern: one outside it
  (a scope without the `scope_` form, generation 0, more than 512 characters) is
  `event.cursor-invalid` (409), where it was `event.source-mismatch`. A cursor inside the pattern
  whose number does not fit 64 bits reads as the largest one: another generation is
  `event.source-mismatch`, a seq or offset beyond the stream `event.cursor-invalid`. A
  process-event cursor whose seq is 2^63 or more is `event.cursor-invalid`, where it was 500
  `state.store-failed`, and an empty process-event cursor is `event.cursor-invalid`, where it was
  422 `request.schema-invalid`.

## [0.14.0] — 2026-10-27

Published by [release run 40558015370](https://github.com/beyond10x/substrate/actions/runs/40558015370)
for tag `0.14.0` at commit `0b9d50c6105cacc7f959eb41d5e65f252084a282`. All three images and the
binaries' `SHA256SUMS` were keyless-signed and verified against `release.yml@refs/tags/0.14.0` by
the release workflow, and each digest resolved anonymously:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.14.0` at `sha256:a22fc8a1707ac750eb86115422e26ecfb2fde64fb3df588e9fced32ef2a52182`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.23.0` at `sha256:c2a50222da154028011a794cc93724043943581ba4ee44051c38dd084b759ff5`, unchanged since 0.11.0 and signed again by this release.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.14.0` at `sha256:c6844980db262412db962228bb263421e285d57226e7c8a3a28fbbb85d589d42`, development-only.
- Binaries: `substrate-daemon-0.14.0-x86_64-unknown-linux-gnu.tar.gz` and `b10x-substrate-0.14.0-x86_64-unknown-linux-gnu.tar.gz`, listed in `SHA256SUMS` (`sha256:521435c3007898ade2a021e13f799dd5789fddc44f81cfce051d186b6c67f480`) and signed in `SHA256SUMS.sigstore.json`.

### Added

- The confinement profile gains `workspace_access`, the wire's `WorkspaceAccess`, re-exported from
  `substrate_host::confinement`, default `ReadWrite` as before. `linux`, and `systemd` around it,
  serve `ReadOnly` and `Scoped` on a host whose probe proved `exec.workspace-scoped-write`: the
  workspace is bound read-only, and each named subtree is bound writable over it by descriptor, so a
  write elsewhere in the workspace fails inside the run and `Scoped` protects the workspace root's
  `.git` from writes in the run. A subtree that is `.git` or lies beneath one is refused
  `confinement.writable-subtree-git` (422), and so, at start, is a subtree that is or holds a
  submodule the workspace's `.gitmodules` registers, because the run could replace the submodule's
  `gitdir:` file and a host `git status` in the root would run Git in it; a malformed list is
  `exec.workspace-access-invalid` (422). Its limits: a nested `.git` inside a writable subtree stays
  writable when no `.gitmodules` registers it; `Scoped` does not protect host Git run inside a
  writable subtree from a repository the run creates there, as `ReadWrite` does not; and a hard link
  made on the host before the run stays writable through a subtree, while the run cannot create one
  itself (`EXDEV`). Every other adapter refuses a non-default access
  `exec.workspace-scoped-write-unserved` (501), and so does `linux` on a host without the fact.
  `sealed_paths` stays refused on `linux` (`confinement.fact-unserved`). The surface change is
  additive: a profile built with `..ConfinementProfile::default()` compiles unchanged, and only a
  struct literal that names every field must name the new one.
- The confinement profile gains `output_retention`, which sets `Head` (the default, unchanged),
  `Tail` or `HeadAndTail` for stdout and stderr separately, within the same byte bound per stream.
  `HeadAndTail` keeps the first half of the bound and the last half. `RunOutput` gains `stdout_kept`
  and `stderr_kept` (`KeptOutput`): the retention applied, the head and tail byte counts, and the
  bytes the stream produced when the adapter read it to its end. `local`, `linux`, `macos`,
  `systemd` and `oci` serve all three modes from one shared buffer. `pod` refuses `Tail` and
  `HeadAndTail` with `confinement.output-retention-unserved` (501), because the log API bounds a
  read only from its start. No bound changes, and a run that does not set it reports the same bytes
  as before.
- The GitHub release carries prebuilt x86_64 Linux binaries: `substrate-daemon-<version>-x86_64-unknown-linux-gnu.tar.gz` and `b10x-substrate-<version>-x86_64-unknown-linux-gnu.tar.gz`, each with `LICENSE`, `THIRD_PARTY_LICENSES.html` and `README.md`, plus `SHA256SUMS` over both and `SHA256SUMS.sigstore.json`, a keyless `cosign sign-blob` bundle by the release workflow's identity, verified with `cosign verify-blob` before the release is created. The binaries come from the Dockerfile's pinned `builder` stage (new target `release-binaries`, which now also builds the CLI). Before any image tag moves, the workflow refuses a binary that needs a glibc newer than 2.35 or a shared library other than OpenSSL 3, zlib, `libgcc_s` and glibc's own, that does not start in a digest-pinned Ubuntu 22.04 image, or an archived daemon that is not byte for byte the daemon of the image being published; a recovery run that reuses a published image archives that image's daemon. A recovery dispatch of a tag whose source predates the `release-binaries` stage publishes the release without binaries and says so in its notes and summary; a tag push without the stage is refused. README.md § *Release binaries* states the runtime needs, the verification commands and both signing identities (`@refs/tags/<version>` for a tag push, `@refs/heads/main` for a recovery dispatch).

### Changed

- The public site is built with Docusaurus on the shared Docs System, with the same pages, paths, grouping and heading IDs, and the start page unchanged. The Mermaid diagrams on the operations and system model pages render as diagrams, code blocks are highlighted, and the adapter matrices show `TRUE`, `UNKNOWN` (proved by the open-time probe on this host) and `FALSE` chips.
- `cargo xtask docs-provenance --site website/build --commit <full-sha>` replaces `cargo xtask build-docs`: it checks the built site, holds the click ratchet on it, and writes `.well-known/b10x-site.json`, `.well-known/b10x-routes.json` and `.nojekyll`. `cargo xtask check-docs` keeps the Markdown checks and the reading-load ratchet without Node, and checks the pages against `website/sidebars.ts` and the start page's links. `cargo xtask docs-baseline` takes `--site` to measure clicks.
- The *Release notes* page is generated from the newest released `CHANGELOG.md` section by `cargo xtask docs-releases`, and `check-docs` fails when the two differ.
- *Getting started* now installs the command line and runs one command under the `oci` or `linux` adapter without a daemon, then shows a named refusal. The daemon walkthrough moves, with its heading IDs, to *Run a bounded command*.

## [0.13.0] — 2026-10-27

Published by [release run 40507411588](https://github.com/beyond10x/substrate/actions/runs/40507411588),
the protected-`main` recovery dispatch for tag `0.13.0`, from tagged commit
`c2b95f2882ec1e425459b23ed9e48dae121ae6d3`. The tag-push
[run 40504625490](https://github.com/beyond10x/substrate/actions/runs/40504625490) pushed the
daemon image and failed at keyless signing before anything was announced; the recovery run checked
that image's source-revision label and shipped binary again and reused it. All three artifacts were
keyless-signed and verified against `release.yml@refs/heads/main` by the release workflow, and each
digest resolved anonymously:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.13.0` at `sha256:81a5d4d5d47520483dd6020549d63bb82ec3b636885c4f6aadab02b5a6040f22`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.23.0` at `sha256:c2a50222da154028011a794cc93724043943581ba4ee44051c38dd084b759ff5`, unchanged since 0.11.0 and signed again by this release.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.13.0` at `sha256:ae0d64f50b7bae805b5bb4d3ceb24abd8bb4cbe32cbd4b9aeb216840c127f5ec`, development-only.

### Added

- The public site explains each confinement adapter (what it enforces, declares, refuses by name and needs, and when to choose it). It also gains an overview of the contracts with the ten families and eleven facts, release notes rendered from the newest released `CHANGELOG.md` section, and `confine run`; the status page moves to 0.12.0. The page list is grouped, marks the current page, and collapses on narrow screens; tables scroll inside focusable regions.
- `cargo xtask check-docs` holds the site's adapter matrices, family, fact and lane tables and CLI Commands table to the specification. It also holds the site to lower-is-better UX ratchets in `website/ux/baseline.json` (clicks per reader task, words per text block), which `cargo xtask docs-baseline` rewrites, and checks the `website/ux/findings/` records.
- The `macos` adapter resolves the selected developer tools' macOS SDK, `clang` and `ar` with `xcrun` outside the sandbox at open, with a cleared environment and `/` as its working directory, and a start gets `SDKROOT`, `CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER`, `CARGO_TARGET_X86_64_APPLE_DARWIN_LINKER`, `CC` and `AR` for each of them its exec subpaths reach, unless its environment names it, so a confined `cargo build` or `cargo test`, and a build script that compiles C, links without reaching the `/usr/bin/cc` shim, which runs `/bin/sh` and `xcodebuild`. A start over the developer tools is refused `exec.sandbox-developer-tools-unresolved` before anything runs, naming why, when the open could not resolve them, when the selected developer tools changed since the open, when the SDK the open resolved is gone, or when its exec subpaths hold the selected developer directory but not a value it needs; nothing is resolved again at start. The Seatbelt policy gains no rule. `tests/seatbelt_adversary.rs` runs the fixture's `cargo test` with no `RUSTC`, `SDKROOT` or linker set by the caller.

### Changed

- The gate workflow's `pod-lane` job runs `scripts/pod-lane.sh`: the `ess_confinement_pod` and `adversary_pod` suites against the `kind` cluster, each required by its own `test result:` line with at least one case passed, none failed, ignored or filtered out, and no case reporting itself absent; the script takes no arguments. `security_review_pod` reads no lane variable and stays in the workspace gate. The job adds a second ServiceAccount bound to the Pod and NetworkPolicy Role without `pods/log` for the no-log case, and names the kind node for the kubelet-stop case, which now waits for the adapter to remove the run's Pod and NetworkPolicy once the kubelet answers again.
- `tests/confinement_public_items.rs` now freezes every type the `confinement` module's public items reach, to a fixed point, beside the module's own items. From the host crate that adds `SecretSlot`, `EgressAperture`, `GitSourceBinding`, `DriverError` and `DriverErrorClass`. From `substrate-wire` it adds `CapabilitySnapshot`, `CapabilityFacts`, `HostDriverKind`, `EgressApertureFact` and the fact types `CapabilityFacts` holds (`StorageQuotaFacts`, `ScratchQuotaFacts`, `ReadOnlyRootFacts`, `ReadOnlyFileFacts`, `ResourceUsageFacts`, `MetricsStreamFacts`, `StreamBoundsFacts`, `AttachmentBoundsFacts`, `ExecutionCapsuleFacts`, `NamespaceFacts`, `CgroupLimitFacts`). The list also covers:
  - an `impl` of a module type in any file of the host crate;
  - the associated types and constants of trait impls on held types;
  - a wire type that shares a name with a module type;
  - a type reached through a renaming `pub use … as …`.

  `tests/confinement-public-items.txt` lists them. Adding, removing or reshaping any of them changes the list.
- `b10x-substrate confine run` names its private group `confine-<pid>-<start time>` (the start time is field 22 of `/proc/<pid>/stat`). Before opening, it removes each such group whose owner has exited (including an owner still unreaped), deepest first, if the group holds no process. It never touches a running owner's group and never kills. Each group it leaves holding a process, or cannot remove, is named on one stderr line, and so is an unreadable root. Under `--output json`, these go instead into the verb's one document, as `left_groups` (`path` and `reason`) in `result` or in `error.data`. The exit status does not change.
- The public site's command-line guide describes how `confine run` removes a killed run's group and `left_groups`; the profiles guide describes the `macos` developer-tool resolution and its refusal.

### Fixed

- An egress aperture's listening socket is shut down when an aperture list fails to install, before its forwarders are killed. Before, only the installing process's descriptor was closed, so a child another thread forked meanwhile could keep the socket accepting connections from inside the run. A list that installs completely closes the installing process's copy without a shutdown, so the forwarder holds the last one and a forwarder that dies mid-run leaves its aperture refusing connections. A descriptor received and then refused inside the install is shut down as well.
- `scripts/delegated-lane.sh` and `scripts/pod-lane.sh` read each suite's log through a here-string. Piped into `grep -q` under `pipefail`, a log longer than a pipe buffer after a match read as no match, so an `ABSENT` line could pass the lane.

## [0.12.0] — 2026-10-27

Published by [release run 40469131133](https://github.com/beyond10x/substrate/actions/runs/40469131133)
from tagged commit `65e1fca7185dfb0a5a116b70b9046b1de5722d68`. All three artifacts were
keyless-signed and verified against `release.yml@refs/tags/0.12.0` by the release workflow, and each
digest resolved anonymously:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.12.0` at `sha256:eca4a8b5118bd012ed9c96d6ffa392d0983ed5375356504c6df56220e4f50802`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.23.0` at `sha256:c2a50222da154028011a794cc93724043943581ba4ee44051c38dd084b759ff5`, unchanged since 0.11.0 and signed again by this release.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.12.0` at `sha256:2d365d7041feaff960fab55bcb1405a44c7b790db7936a3f3bdf1b0e78683403`, development-only.

### Added

- The confinement contract is specified as the ESS domain `substrate.confinement` (ADR 0044): ten contract families, six adapters with their declared facts and named refusals, 49 authored scenarios named by adapter and lane, checked against the interpreted reference by `cargo xtask check-ess`.
- `substrate_host::confinement` implements that contract in Rust (ADR 0044): `ConfinementProfile`, the `ConfinementAdapter` trait, the `linux` adapter over the host driver, the declared-insecure `local` adapter, the six-adapter registry and refusing `macos`, `systemd`, `oci` and `pod` stubs, with the authored scenarios executed by `tests/ess_confinement_local.rs` (portable) and `tests/ess_confinement_linux.rs` (delegated).
- The `macos` confinement adapter (ADR 0037, ADR 0109 S1) runs a command under a Seatbelt profile through `confinement::open`, refuses `limits`, `network_egress`, `whole_tree_kill` and a read-only root mounted away from its host path by name, fails closed on the Seatbelt probe, and is proved on the `macos-15` job.
- The `systemd` confinement adapter (ADR 0109 decision 3) asks the user's systemd manager for one transient `Delegate=yes` scope holding the embedding process: around `local` each run gets its own bounded cgroup (pids, memory with no swap, timeout, cumulative CPU, `cgroup.kill`) and stays declared insecure; around `linux` the scope is the host driver's delegated cgroup root. Without a reachable user manager it is refused `confinement.adapter-unserved`; `tests/ess_confinement_systemd.rs` runs every `systemd` scenario of the suite and real runs under `scripts/delegated-lane.sh`.
- The `oci` confinement adapter runs each run in one Docker or podman container (ADR 0044 decision 8): the image by sha256 digest only, no network, every capability dropped, a read-only root, the profile's bounds as `--pids-limit`, `--memory`, `--memory-swap` and `--cpus`, and the container removed after `wait`, a kill or a timeout; `tests/ess_confinement_oci.rs` executes the `oci` scenarios against Docker where `SUBSTRATE_OCI_LANE=1`, which the CI gate job sets.
- The `pod` confinement adapter runs each start as one Kubernetes Pod beside a default-deny NetworkPolicy in the operator's namespace (design 28): restricted Pod posture, an image by digest, requests equal to limits, a 1 GiB ephemeral-storage and workspace bound unless the operator states another, `activeDeadlineSeconds` from the wall bound, the argv and environment passed literally (every `$` written `$$`), the Pod never force-deleted and its policy deleted only once the Pod is confirmed gone (otherwise the run reads `Unknown`), open refused without `pods/log` access, an unreadable log reported as an error and never as empty output, and every Pod field a request cannot choose refused by name before any API call; `RunObservation` gains `memory_oom_kills`, which `pod` reads from the container's terminated state and every other adapter leaves absent; `tests/ess_confinement_pod.rs` checks the rendered Pod against a golden manifest and runs the `pod` lane against a pinned `kind` cluster in the gate workflow's `pod-lane` job.
- The `macos` adapter's build policy (ADR 0109 S2) proves `sealed_paths`, `exec_subpaths` and `private_tmpdir` by a Seatbelt probe at open: sealed workspace paths and the directories above them stay unwritable, programs run beneath declared subpaths (the workspace, a declared root, system and developer directories), and each run gets its own `TMPDIR`, removed before `wait` returns; `tests/seatbelt_adversary.rs` runs `cargo test --offline` of a fixture crate with a vendored dependency and a build script under it on the `macos-15` job.
- The `macos` adapter refuses a relative exec subpath with a symlink component (`exec.sandbox-path-unrepresentable`) and any `DYLD_*` environment variable (`exec.environment-refused`) before anything runs; it makes a run's private `TMPDIR` removable before removing it and writes a `private_tmpdir_left` audit record when removal still fails; a policy with an exec subpath reads `/private/etc/ssl` and the Xcode licence record, so cargo and `xcrun` start under it. ADR 0037's gap table records the unscoped `sysctl-read`.
- The `confinement` module's consumer surface is proved and frozen: `tests/consumer_surface.rs` chooses adapters by `served_families` and facts only and runs a read-only toolchain root, a workspace writing `target/`, a working directory beneath it, a build into a declared writable install root and a `--version` run of the result (portable lane on `local`, which refuses each filesystem view as `confinement.family-unserved`; delegated lane on `linux`, where every need runs); `tests/confinement_public_items.rs` fails when a public item of the module is added, removed or changes signature without `tests/confinement-public-items.txt`; the public site gains *Choose a confinement profile*.
- `b10x-substrate confine run` runs a command through `confinement::open` without a daemon, with the sandbox repository's flags (`--dir`, `--ro`, `--net`, `--backend linux|oci`, `--image`, `--dry-run`, `--local <reason>`): every refusal exits 2 before anything runs, `--image` is admitted only with `--backend oci` and by sha256 digest (elsewhere it is `confinement.fact-unserved: image_digest_pinned`), `--local` says `adapter=local declared_insecure=<reason>` on stderr, and `tests/sandbox_parity.rs` proves the linux and oci renders of the verb's own command carry sandbox's bubblewrap and Docker flags apart from six it names. Every run gets sandbox's five baseline variables (`PATH=/usr/bin:/bin`, `HOME=/tmp`, `LANG` and `LC_ALL` `C.UTF-8`, `TZ=UTC`). `linux` reads its delegated cgroup v2 root from `SUBSTRATE_CONFINE_CGROUP_ROOT`, never the daemon's `SUBSTRATE_CGROUP_ROOT`, and opens its driver on a private group it makes beneath that root and removes at exit, so concurrent invocations and a daemon on the same root never reconcile each other's runs; a `--dir` whose name is outside `[A-Za-z0-9_-]+` is refused naming that rule; a relative `--ro` resolves `.` and `..` lexically; `--dry-run` meets the admission a run meets and says its descriptor numbers are local to the render; the private state directory is mode 0700; SIGINT and SIGTERM kill the run, remove the state directory and the private group, and exit 128 plus the signal. The host driver's open-time workspace probe no longer writes to the embedding process's stdout or stderr.

### Changed

- The specification and CI use ESS 0.70.0 (was 0.69.2); the suites, wire types and CLI package regenerate unchanged apart from the generator header.

## [0.11.0] — 2026-10-26

Published by [release run 40349695547](https://github.com/beyond10x/substrate/actions/runs/40349695547)
from tagged commit `2f886f2a2de2ff072a5d3ad755e333f7c8a7166b`. All three artifacts were
keyless-signed and verified against `release.yml@refs/tags/0.11.0` by the release workflow, and each
digest resolved anonymously:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.11.0` at `sha256:ad4adf6fce067355d2d3df7dfd0511ccedb723fafb194f5b28f7f70020be440a`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.23.0` at `sha256:c2a50222da154028011a794cc93724043943581ba4ee44051c38dd084b759ff5`, first published by this release.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.11.0` at `sha256:70f9d5046e753618ddfb49972b0b159cc93301d46a9e1d247d86ddaa0f6512e3`, development-only.

### Added

- Development contract bundle `substrate-wire/0.23.0`, additive over `0.22.0` with no new route.
  It publishes the optional `read_only_roots` start list (at most 4 `{host_path, mount}` entries),
  the `exec.read-only-roots` fact `{"max_roots": 4}`, the applied `read_only_roots` record and
  three named refusals (`exec.read-only-root-invalid`, `-absent`, `-not-a-directory`, 422)
  (ADR 0010). The exec applied record now admits `secret_slots` and `read_only_files`, which
  earlier bundles wrongly rejected; those bundles stay frozen.
- Bundle `0.23.0`: the session start's `exec` object publishes `scratch`, `measurements` and
  `workspace_access` with the same schemas as exec start, and both starts publish the refusals
  these members have always raised (design 27). No refusal is new.
- Capability facts `events.stream-bounds` and `metrics.stream-bounds` (`per_subject` 4, `global`
  64, `lifetime_ms` 3600000, `refusal`) and `sessions.attachment-bounds` (`per_session` 1,
  `per_subject` 16, `global` 32, `lifetime_ms` 3600000, `refusal`
  `session.attachment-capacity`), published in bundle `0.23.0` (ADR 0042).
- A v1 directory page and a v2 tree name the entries they omit (a FIFO, socket, device or
  non-UTF-8 name) in the `x-b10x-omitted-entries` response header, sent only when at least one
  was omitted; bundle `0.23.0` publishes it as an `x-b10x-response-headers` annotation
  (ADR 0043). The v2 tree's `truncated` still answers true for an omission as well as for the
  limit; the header tells them apart. The Rust SDK adds `Workspace::tree_with_omissions` and
  `Workspace::read_directory_with_omissions`; `tree` and `read_directory` are unchanged.
- `cargo xtask quota-fixture run` builds the checked-in recipe `fixtures/quota-lab/` and runs
  the seven `real_quota_*` cases on an ext4 project-quota loop filesystem in a container, adding
  only `SYS_ADMIN` and never `--privileged`. It runs from a `git archive` snapshot of `HEAD` and
  prints a `Quota-lane:` record only when the checkout was clean before and after and `HEAD` did
  not move.
- README § Serving exec states what the published daemon image carries for exec (bubblewrap
  0.11.2 and socat) and the four things a deployment still supplies before exec is advertised.
- ADR 0041 records the one-hour session attachment lifetime, killed on expiry, disconnect or
  protocol error, with a one-shot attachment right.

### Changed

- Every workspace package and its exact internal version edges move from 0.10.0 to 0.11.0. Minor:
  `substrate-wire/0.23.0` adds read-only roots, session-start exec fields and stream bounds.
- The daemon and the Rust SDK advertise `substrate-wire/0.23.0`.
- A confined exec's `socket(2)` is an argument allowlist: `AF_INET`/`AF_INET6` with protocol 0,
  TCP or UDP, `AF_NETLINK` with `NETLINK_ROUTE`, and the existing `AF_UNIX` floor;
  `socketpair(2)` admits only `AF_UNIX` stream and seqpacket pairs; `ioctl(TIOCSETD)` and every
  x32 syscall are refused, each with `EACCES` (ADR 0039). A confined child can no longer make the
  host kernel autoload `sctp`, `n_hdlc` or `scsi_transport_iscsi` through these calls.
- Hosted admission reuses its connections to Identity through a bounded keep-alive pool (at most
  8 idle, closed after 30 s idle, never reused after an error, a refusal or a close-requesting
  response, retried once on a fresh connection only when the request was never sent). Every
  request still resolves online, so revocation applies to the next request (ADR 0040).
- An upgraded WebSocket (event stream, metrics stream or session attachment) hands its
  connection's transport slot to its stream at the upgrade, so streams inside their caps no
  longer block co-located callers from connecting (ADR 0042). One subject holds at most 16
  session attachments; the 17th is refused `session.attachment-capacity` (429).
- `GET /v1/metrics/stream` refuses `501 exec.metrics-unserved` before the upgrade on a host that
  does not publish `metrics.stream`.
- The daemon refuses `scratch: null`, a storage `max_bytes` that is not a multiple of 1024 (exec,
  session and workspace storage) and a measurement listed twice as `request.schema-invalid`
  (422), as the published schemas always did. A misaligned workspace quota was `429
  storage.quota-limit` before.
- A release refuses unless its annotated tag, or the `quota_evidence` dispatch input, carries
  `Quota-lane: <sha> <case-count> <RFC 3339 UTC>` for the tagged commit. Both lane records are
  refused when they span more than one line, lack exactly three fields, appear twice in the tag,
  or name a timestamp that is not a real UTC instant.
- The specification, its generated suites and wire types, and CI use ESS 0.69.2 (was 0.68.0);
  generated vocabulary variants carry their spelling's name, so the hand-written aliases are gone.

### Fixed

- An exec recorded `unknown` because its cgroup could not be proven empty is killed again on
  lease cleanup and once per maintenance round until its tree is proven gone, instead of keeping
  its processes until the daemon restarts.
- `session.retire` refuses a session in `unknown` until recovery has recorded its tree as
  physically gone.
- Removing an exec's cgroup removes nested cgroups deepest first (at most 32 levels and 256
  groups, never following a symlink), so an empty nested group no longer pins the exec's slot.
- The host driver checks the `exec.read-only-roots` fact before opening any caller-named root,
  and refuses `exec.sandbox-unavailable` without it.
- `cargo xtask check-secrets` counts only commits Gitleaks scans, so a delete-only, binary-only
  or mode-only commit no longer fails the gate; it runs without textconv drivers, replace objects
  or grafts, diffs merges with `--diff-merges=separate`, and refuses a shallow repository.

## [0.10.0] — 2026-10-22

Published by [release run 39866527468](https://github.com/beyond10x/substrate/actions/runs/39866527468)
from tagged commit `105cf718bc6a5314486c78f5fd93fabed290e30e`. All three artifacts were
keyless-signed and verified against `release.yml@refs/tags/0.10.0` by the release workflow, and each
digest resolved anonymously:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.10.0` at `sha256:db404a84e6ba528dfeed5c3765d79c80d858cd0e6b5d8ed881aa7eb8bca80fd3`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.22.0` at `sha256:adb6257379abb402ff1e906c0d86a240cb2682939925796fc37a9bc046d356cd`, first published by this release.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.10.0` at `sha256:751cb27ad1799c0f67f3f10ca0842486c8117c80757f3185164b8e5f4d40c380`, development-only.

### Added

- Development contract bundle `substrate-wire/0.22.0` (ADR 0038), additive over `0.21.0` with
  its 44 routes unchanged. The daemon and SDK advertise it at inner `bundle.json` digest
  `5d551f08c3b680c144359b13ff99a7da2853003c4fcc9665a32b21ce85e146da`. `cargo xtask check-bundle
  0.22.0` holds its bound, reserved mounts, facts, refusals, vectors and compatibility text to the
  wire constants, and the gate checks it beside every earlier bundle. Its `writable-roots` register
  publishes the six host refusals beside the eight lexical and unserved ones, as `0.21.0` publishes
  the read-only-file host codes: `exec.writable-root-absent`, `-not-a-directory`, `-not-owned`,
  `-not-git`, `-own-workspace` and `-workspace-duplicate`, each 422 `refused`.
- An exec or session start may name `writable_roots`, at most `MAX_WRITABLE_ROOTS` (8) entries,
  each either `{host, mount}` naming an operator-declared host root or `{workspace, mount}` naming
  a Git checkout workspace. A start that names none serializes and hashes as before. The daemon and
  host refuse `exec.writable-roots-exceeded`, `exec.writable-root-name-invalid`,
  `exec.writable-root-mount-invalid`, `exec.writable-root-mount-reserved`,
  `exec.writable-root-mount-duplicate` and `exec.writable-root-mount-overlap` (422) before any
  capability is consulted, then `exec.writable-roots-host-unserved` and
  `exec.writable-roots-git-unserved` (501) with the root's name.
- Writable host roots (ADR 0038 kind 1). `substrate-daemon --writable-root <name>=<path>`
  (repeatable, `SUBSTRATE_WRITABLE_ROOT`) declares a host directory a start may name. Startup
  refuses, naming the root, a name outside the root-name set or declared twice, and a path that is
  not absolute and normal, does not exist, is not a directory, is reached through a symlink, is not
  owned by the daemon's uid, lies under or contains the workspace root or the state directory, or
  equals or contains the API socket, the daemon executable, the bubblewrap binary, a secret-slot
  source, the CA bundle, the TLS private key or certificate chain, the hosted Identity CA bundle,
  the static-bearer file or the delegated cgroup root, each compared as written and as resolved.
  A path that is not UTF-8 stops startup with `config.writable-root-invalid` (ADR 0038 decision 2).
  The host publishes `exec.writable-roots.host`, the declared names, only when roots are declared
  and a throwaway sandbox proved a root bound by descriptor writable beneath a read-only parent,
  with no descriptor left resolving to either; otherwise the fact is absent and every host root is
  `exec.writable-roots-host-unserved` (501). An undeclared name stays unserved by name. At each
  start the driver opens every named root once, `openat2` with `RESOLVE_NO_SYMLINKS`, checks on
  that descriptor that it is a directory this uid owns, and bubblewrap mounts the descriptor with
  `--bind-fd`, so a rename or symlink swap after admission cannot redirect the mount. A root that is
  gone is `exec.writable-root-absent`, one that is not a directory or is reached through a symlink
  is `exec.writable-root-not-a-directory`, and one this uid does not own is
  `exec.writable-root-not-owned` (422), each naming the root. The declared roots and their paths
  move the configuration generation; a daemon that declares none keeps its generation.
- Writable Git roots (ADR 0038 kind 2). A start may name `{workspace, mount}` for a Ready
  workspace of the same deployment and subject that was created from a Git source; the host binds
  that workspace's directory writable by descriptor at `mount`, `.git` included, so a program can
  commit in the checkout, and its storage quota still applies. The host publishes
  `exec.writable-roots.git` only when it serves `workspace.git` and the writable-bind probe passes;
  otherwise every Git root is `exec.writable-roots-git-unserved` (501). Before dispatch, and
  recorded in the operation ledger, the daemon refuses the start's own workspace
  (`exec.writable-root-own-workspace`), a workspace named twice
  (`exec.writable-root-workspace-duplicate`) and an empty or adopted workspace
  (`exec.writable-root-not-git`), each 422 naming the workspace; an unknown workspace or another
  subject's answers the same 404 `resource.not-found`, and one that is not Ready answers 409
  `workspace.not-ready`, both at `writable_roots`. The start locks its own workspace and every Git
  root in one order through dispatch. The transaction that accepts the start checks again that its
  own workspace and every Git root are Ready with no lapsed lease; one whose lease fell due since
  admission is frozen there and the start answers 409 `workspace.not-ready`, not retriable, never
  500 `state.store-failed`. The exec row records the Git roots it binds in the
  transaction that accepts it (a new `git_root_workspaces` column; an existing store fills it from
  each exec's applied record), so a workspace an Accepted, Running or Unknown exec binds is not
  destroyed under it (`workspace.execs-active`, 409), and workspace lease expiry kills every exec
  that binds the workspace, as it kills the execs in it, before it ends the workspace. Bundle
  `0.22.0` publishes these three codes with the three host-path refusals above.
- A `workdir` may lie at or beneath a writable root mount, and the mount runs the program there.
  The applied confinement record gains an optional `writable_roots` list (kind, name or workspace
  id, host path, mount), filled from what was bound.
- The clean-room runtime vectors declare one writable root: the portable lane refuses it unserved,
  and the delegated lane binds it, sees the write on the host with its parent and sibling
  unchanged, runs a working directory beneath its mount, and refuses it by name once its path is
  swapped for a symlink. A second daemon declares a Git source served over HTTPS on loopback: the
  portable lane refuses its Git workspace as a Git root unserved (111 cases in all), and the
  delegated lane (167 cases) has a child commit in the mounted checkout, reads the commit on the
  host and in the change-set route, and refuses each named Git-root case before dispatch.

### Changed

- Every workspace package and its exact internal version edges move from 0.9.0 to 0.10.0. Minor:
  `substrate-wire/0.22.0` adds `writable_roots` as new public surface.

## [0.9.0] — 2026-10-22

Published by [release run 39756033654](https://github.com/beyond10x/substrate/actions/runs/39756033654)
from tagged commit `9c5f38be3f22234367dfc068c7d34cd560e8f6fd`. All three artifacts were
keyless-signed and verified against `release.yml@refs/tags/0.9.0` by the release workflow, and each
digest resolved anonymously:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.9.0` at `sha256:da28e2c86f3753e5a566e31ffa6652d05caecc87d9ece96d3929742dbe6752c3`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.21.0` at `sha256:448423df3fd7669053636732a407af629305dac25e32a84482e15cb72da22b01`, first published by this release.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.9.0` at `sha256:5ba10859d46cff8223c5b3fa6947509fc8e150406d5b916f95272ff9f2f3d830`, development-only.

### Added

- Development contract bundle `substrate-wire/0.21.0` (design 26), additive over `0.20.0` with
  its 44 routes unchanged. The daemon and SDK advertise it at inner `bundle.json` digest
  `044b3099d8e5a1108cc75cf3b03f1ea4d250ee4e34266cf493276fe4a9a0fe15`. `cargo xtask check-bundle
  0.21.0` holds its bounds, refusals, vectors and compatibility text to the wire constants, and
  the gate checks it beside every earlier bundle.
- An exec or session start may name `workdir`, the directory the program starts in. It must be an
  absolute, lexically normal path of at most `MAX_WORKDIR_BYTES` (4096) bytes at or beneath a
  mount the start places: `/workspace`, a declared read-only root, `/scratch` with scratch, or
  `/runtime` with a capsule. The daemon refuses `exec.workdir-invalid` and
  `exec.workdir-outside-mounts` (422) before dispatch. The Linux host publishes the
  `exec.workdir` fact only after a throwaway sandbox ran in a named directory and refused an absent
  one; without it a start that names a directory is `exec.workdir-unserved` (501). The host walks
  the directory beneath the object its mount binds with guarded `openat2` before anything runs,
  refuses an absent, non-directory or symlinked one as `exec.workdir-missing` (422), names a
  directory removed after that check by bubblewrap's exact `--chdir` diagnostic on the
  observation, and reports the directory on the applied record.
- A sandbox may name `apertures`, a list of two to `MAX_EGRESS_APERTURES` (4) distinct aperture
  names, instead of one `aperture`. Every name follows the single-aperture rules, answered at
  `sandbox.apertures`; a list of one is `exec.apertures-too-few`, more than four
  `exec.apertures-too-many`, a repeated name `exec.aperture-listed-twice`, and a list beside
  `aperture` or without network `aperture` `exec.aperture-mode-mismatch` (all 422). Each name must
  be declared (`exec.aperture-undeclared`, 501). The applied network gains a third form, an array
  whose elements carry the `listen` address; a single aperture keeps its `0.20.0` object.
- The Linux host installs every listed aperture in one sandbox, the n-th listening on
  `127.0.0.n`, and reports each in the applied array with its `listen` address. Before anything is
  installed it refuses `exec.aperture-host-listed-twice` (422) when two listed apertures declare
  one host name (ASCII case-insensitive, without a trailing `.`), or when any but the first
  declares `localhost`, which the generated `/etc/hosts` already gives to the first listen
  address. The generated mapping refuses the same set again as `exec.aperture-install-failed`, and
  a listed set that names nothing is refused as `exec.apertures-too-few` at the host as well as
  the wire, so it never runs without a network.
- The clean-room runtime vectors cover both: 99 portable cases (was 90) and 147 delegated cases
  (was 132), including programs started beneath the workspace and a declared root, absent or
  symlinked directories refused before dispatch, a run that reads from two apertures and reports
  both, and a list refused `exec.aperture-host-listed-twice` for `localhost` listed second.

### Changed

- The host checks a working directory beneath a declared read-only root through the descriptor
  admission pinned for that root, not by resolving its path again, so a rename or swap after
  admission cannot change which directory is checked.
- Declared read-only roots are opened once at admission and mounted by descriptor.
- Every workspace package and its exact internal version edges move from 0.8.0 to 0.9.0. Minor:
  `substrate-wire/0.21.0` adds `workdir` and `apertures` as new public surface.

### Fixed

- The host read bubblewrap's `--info-fd` report only up to the child pid and then closed the
  pipe; bubblewrap's next write could take `SIGPIPE`, and an exec with apertures was refused
  `exec.aperture-install-failed`. The host now reads the report to its closing brace.

## [0.8.0] — 2026-10-22

Published by [release run 39699794271](https://github.com/beyond10x/substrate/actions/runs/39699794271)
from tagged commit `3798b86faafcb995c20b15749b6e97513037b5e9`; its first attempt failed on a GHCR
`unknown blob` before any tag was written, and the re-run of that job published. All three
artifacts were keyless-signed and verified against `release.yml@refs/tags/0.8.0` by the release
workflow, and each digest resolved anonymously:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.8.0` at `sha256:180a5716366d7811a878aa1aaff23c41c3a52b7756f851a9f3d6df99bc2f146e`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.20.0` at `sha256:007a18088e2af6af70f02cbc951208f66d4310b00eaa6a2fda4991399670634c`, first published by this release.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.8.0` at `sha256:506e1c09e5a05d1864bbb202e70f73a72e5fd6ec21464c9124c09307c882e5ef`, development-only.

### Added

- The clean-room runtime vectors drive `workspace.adopt` through the shipped daemon: an operator's
  directory without the `ws_` prefix is adopted, out-of-set root names are refused as
  `request.schema-invalid` before dispatch and replayed from the ledger, an exec addressing the
  directory by its root name is refused, and destroying it leaves the operator's files. On the
  delegated lane an exec runs confined in the adopted directory with its output and exit observed,
  and the isolation cases run against the adopted workspace as well as a created one; on the
  portable lane the adopted exec is `exec.sandbox-unavailable`. A no-nested-user-namespace case
  joins the isolation cases.
- The clean-room route inventory reads the `0.20.0` operation registry and probes the seven
  host-process routes through the shipped daemon. Without a delegated cgroup `process.host` is not
  published, a start, stop, stop by owner and lease renewal answer `process.host-unserved` (501),
  the list is empty and an unknown record is `process.not-found`; with one, `process.host` is
  published, a start without a profile is `process.profile-required` and nothing runs. The runtime
  vectors grow to 90 portable and 132 delegated cases.
- Development contract bundle `substrate-wire/0.20.0`, the additive successor of `0.19.0` (ADR 0036
  S1 to S7 and S11): the seven host-process routes under `/v1/processes` with the `process` scope,
  the optional `process.host` capability fact, the closed `process` record and log tail, their
  bounds, the seventeen named refusals and the shared `lease.expired` (409) on lease renewal, each
  held to its `substrate_wire` constant by `cargo xtask check-bundle 0.20.0`. The daemon and Rust
  SDK advertise it.
- `substrate_wire`: the host-process wire types generated from `spec/host-processes/wire.yaml`,
  their bounds, refusals, `PROCESS_SHARED_REFUSALS` (`LEASE_EXPIRED`), `PROCESS_HOST_FACT` and
  `PROCESS_ID_PREFIX`.
- The daemon serves the host-process routes (ADR 0036 S1 to S7 and S11) on a local Unix socket
  only: `proc_` ids, the `process` scope, `process.host` published only with a delegated cgroup,
  one cgroup per process with whole-tree stop, renewable leases and hard deadlines on a supervisor
  clock, bounded owner-private logs, and restart re-attachment by cgroup membership. The daemon
  holds the supervisor through the `ProcessSupervisor` and `ProcessLogs` port traits. A stop that
  lands while a process starts never leaves it running unsupervised, a failed re-attachment is
  retried, and every start operation is concluded after a restart. Restart reconciliation tells
  this run's records from an earlier run's by a per-run id stored on each record, so a wall-clock
  step back across a restart neither orphans a running process nor abandons a dispatched start.
- `b10x-substrate-host` gains `seatbelt`, the macOS confinement primitive of
  [ADR 0037](adr/0037-macos-confinement-is-the-platform-sandbox.md). A `SeatbeltPolicy` (one
  writable workspace, read-only roots, an exec allowlist, no network) renders a `(deny default)`
  SBPL profile; on macOS a command runs under it through `/usr/bin/sandbox-exec` with a cleared
  environment, null stdin and its own process group. A path SBPL cannot carry as a plain literal
  is refused as `exec.sandbox-path-unrepresentable`, a program outside the allowlist as
  `exec.sandbox-program-unlisted`, and a missing `sandbox-exec` as `exec.sandbox-unavailable`,
  each before anything runs. The profile allows reading the root directory listing because the
  dynamic loader aborts without it. `HostDriver::open` still refuses on macOS; no wire change.
- The macOS workflow runs `crates/substrate-host/tests/seatbelt_adversary.rs` on `macos-15`: seven
  attacks on the profile, each paired with a control that succeeds where the profile allows it, and
  the step fails unless all seven ran.

### Changed

- The specification pins ESS 0.67.0, and its suites and generated wire types are regenerated with
  it. The generated `RootName` decoder now checks the root-name alphabet and length; the adopt
  input bypasses that check so an out-of-set name is still refused by the adopt admission with its
  operation recorded.
- `scripts/delegated-lane.sh` also runs the delegated cases of the daemon's host-process tests.

### Fixed

- Exec binds a workspace by a descriptor opened beneath the workspaces root without following
  symlinks (`--bind-fd`), so an adopted directory swapped for a symlink after adoption never mounts
  the link's target: a swapped symlink or file is `workspace.path-escape` and a removed entry
  `resource.not-found`, before any mount. Scoped access walks its writable subtrees beneath that
  descriptor, and exec pins the workspace beneath the driver's own root descriptor.

## [0.7.18] — 2026-10-21

Published by [release run 39580183130](https://github.com/beyond10x/substrate/actions/runs/39580183130)
from tagged commit `17e0e96946b9588c150298ac0f951211681b2043`. All three artifacts were
keyless-signed and verified against `release.yml@refs/tags/0.7.18` by the release workflow, and
each tag resolved anonymously to its released digest:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.7.18` at `sha256:b532d3c6aca309f606d551c02ea5b977292bfbee641337fece57145a51be41d8`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.19.0` at `sha256:5c392e33f56a24ac18ab50e4c86d5bfce4bbe1dbe1c122e102a2f7f2b00a8e91`, the byte-identical bundle first published by 0.7.17, signed again with this release's identity.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.7.18` at `sha256:9d5b43505dd6712c494789e8d3aba8bb047e54ae6252cf0c1c803db3e3108302`, development-only.

The [release notes](https://github.com/beyond10x/substrate/releases/tag/0.7.18) provide exact
signature verification commands and the successful 107-case delegated confinement record. Rust
consumers pin the Git revision `17e0e96946b9588c150298ac0f951211681b2043` or the tag.

### Changed

- `b10x-substrate-host` compiles on macOS and every other non-Linux target. Its Linux modules are
  gated on `target_os = "linux"`; elsewhere `HostDriver::open` refuses with
  `host.platform-unserved` (class `unserved`, address `host.platform`) and
  `HostProcessSupervisor::open` with `process.host-unserved`, both before touching the host. Linux
  behaviour and the public paths of `EgressAperture`, `ExecObservation`, `PipeFrame` and
  `PipeStream` are unchanged. 0.7.17 failed with 83 errors on `aarch64-apple-darwin`.
- CI: a macOS job checks, lints and tests `b10x-substrate-host` on every pull request.

### Security

- `rustls-webpki` 0.103.15 → 0.103.16 for RUSTSEC-2026-0382 (certificate verification may accept
  distrusted intermediates).

## [0.7.17] — 2026-10-17

Published by [release run 39047185868](https://github.com/beyond10x/substrate/actions/runs/39047185868)
from tagged commit `00fa634cb24eb307946bfe3bbe40142f4b7a469a`. All three artifacts were
keyless-signed and verified against `release.yml@refs/tags/0.7.17` by the release workflow, and
each tag resolved anonymously to its released digest:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.7.17` at `sha256:ce42397ecc80a2ee1c98d25f8341f9ebfb8ca6ef4f678d3b8552be05de5f8137`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.19.0` at `sha256:5c392e33f56a24ac18ab50e4c86d5bfce4bbe1dbe1c122e102a2f7f2b00a8e91`, annotated `development`, first published by this release.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.7.17` at `sha256:cda26e25cf3f09d6675c71242f540fee283ba38b008b95f35f3d02da95ace0d2`, development-only.

The [release notes](https://github.com/beyond10x/substrate/releases/tag/0.7.17) provide exact
signature verification commands and the successful 107-case delegated confinement record. The
`b10x-substrate` client installs from the tag with
`cargo install --git https://github.com/beyond10x/substrate --tag 0.7.17 b10x-substrate-cli --locked`.

### Added

- `workspace.adopt` at `POST /v1/workspaces/adopt` (ADR 0035): serves a directory the operator
  placed under the workspace root, named by `root_name` (ASCII alphanumerics, `_` and `-`, at most
  255 bytes, no leading `-`). The row is Ready, owned by the caller, and gets a minted `ws_…` id;
  the wire `workspace-id` pattern is unchanged. An adopted workspace has no lease expiry and no
  project quota, and `workspace.destroy` forgets its row and leaves the directory. Refusals use
  existing codes and are recorded before any driver dispatch.
- Development contract bundle `substrate-wire/0.19.0`, the additive successor of `0.18.0`: the
  `workspace.adopt` operation and route, and the read-only `origin` (`created` or `adopted`) and
  `root_name` fields on the workspace resource. The daemon and Rust SDK advertise it.
- `spec/host-processes`: the ESS domain of the host-process family (ADR 0036) with its scenarios
  and generated suite, and the store and host groundwork for it in `substrate-store` and
  `substrate-host`: process records with owner, reason, lease and wall-clock deadline, one cgroup
  per process with whole-tree stop, bounded per-process logs and observed listening ports. No
  daemon route serves host processes yet.

### Changed

- ADR 0034 (a workspace addressed by its root name) is superseded by ADR 0035; its widening of
  `workspace-id` never shipped.
- `cargo xtask check-secrets` expects Gitleaks to count every reachable commit that emits a patch,
  roots included, and names each commit that carries none instead of counting it.

## [0.7.16] — 2026-10-16

Published by [release run 38931900566](https://github.com/beyond10x/substrate/actions/runs/38931900566)
from tagged commit `6245807636b432e3f61fb1aa662af8a81c37ea8a`. All three artifacts were
keyless-signed and verified against `release.yml@refs/tags/0.7.16` by the release workflow, and
each tag resolved anonymously to its released digest:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.7.16` at `sha256:9a5fa7ab955db5773fc9b6ce746b38a61d74304014f1a5f94aa761ec6199fdcd`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.18.0` at `sha256:0fc268003bcb02645759cb916f0790359598943c07fa3647320821f2375450ae`, annotated `development`, the byte-identical bundle 0.7.13 published, signed again with this release's identity.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.7.16` at `sha256:3116fc5638841719c74d6c1765beb2017c218cda3dfa1dd8ed6e51582aaca017`, development-only.

The [release notes](https://github.com/beyond10x/substrate/releases/tag/0.7.16) provide exact
signature verification commands and the successful 106-case delegated confinement record. The
`b10x-substrate` client installs from the tag with
`cargo install --git https://github.com/beyond10x/substrate --tag 0.7.16 b10x-substrate-cli --locked`.

### Added

- `spec/client`: the client CLI's presentation domain and `ess-cli/2` binding for the
  `b10x-substrate` binary, with its generated contract package in `spec/generated/cli`.
  `cargo xtask check-ess` validates both and fails on drift in the package. It types the
  commands, arguments and refusal the CLI presents; observations stay under the released bundle's
  authority, and no conformance suite runs for it.
- `b10x-substrate`, a command-line client of the daemon socket (`crates/b10x-substrate-cli`,
  `publish = false`) over `b10x-substrate-sdk` only: machine facts, workspace create, show, renew
  and destroy, exec run and show, session show and signal, operation show, metrics and events.
  `--output json` prints the binding's envelope with a daemon refusal's named code in
  `error.data.code`; `exec run` passes output through and exits with the command's status. A
  test holds the clap command line to `spec/generated/cli/binding.json`, and the story's five
  scenarios run against the shipped daemon. No route, wire field or bundle changes.
  Install it from a checkout with `cargo install --path crates/b10x-substrate-cli --locked`.

### Changed

- The executable specification is pinned to ESS 0.60.0. The committed operations suite is
  unchanged; the generated capture type differs only in its generator header.

## [0.7.15] — 2026-10-14

Published by [release run 38646569421](https://github.com/beyond10x/substrate/actions/runs/38646569421)
from tagged commit `abc5ea2c9ebd490420b4205d0913ad721c41b3a1`. All three artifacts were
keyless-signed and verified against `release.yml@refs/tags/0.7.15` by the release workflow, and
each tag resolved anonymously to its released digest:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.7.15` at `sha256:2367f049ddc022a452b2aa04e8afcc8b8d36fb1472267578d5a596fbce4f6073`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.18.0` at `sha256:0fc268003bcb02645759cb916f0790359598943c07fa3647320821f2375450ae`, annotated `development`, the byte-identical bundle 0.7.13 published, signed again with this release's identity.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.7.15` at `sha256:8760c096fbd4a825560f207a4bdac018b3b3a3e92c97c67a3a4435fefb29e472`, development-only.

The [release notes](https://github.com/beyond10x/substrate/releases/tag/0.7.15) provide exact
signature verification commands and the successful 106-case delegated confinement record.

### Security

- A workspace file read, a digested read and the current-content observation of a
  compare-and-set replace, edit or patch no longer block on a FIFO a confined process created at
  the requested path: the file is opened non-blocking and refused as a non-regular file, as
  before. One `mkfifo` and one read request could otherwise park a daemon worker indefinitely.

### Changed

- Containment after a failed WebSocket upgrade no longer runs in a detached task. The daemon's
  containment step performs it, and that step stops with the lease sweeper on every shutdown path,
  including the early return of TLS identity setup.

### Fixed

- A claimed pipe session whose containment kill the driver refused or did not answer is retried
  until the kill is proven, the exec is terminal or its lease has expired; before, only lease
  expiry ended it. Retries run in their own containment step, so a kill the driver never answers
  holds up no other maintenance. Each round takes up to 64 pending sessions, least recently
  attempted first; an exec that ends `unknown` leaves the step with a warning rather than being
  reported as terminated; a repeated failure is logged on its 1st, 2nd, 4th, 8th attempt and
  so on.
- A directory page and the v2 workspace tree no longer refuse with `workspace.path-escape` when a
  directory holds a FIFO, a socket or a name that is not UTF-8. Such entries are omitted, as `.git`
  is, and the tree answers `truncated: true` when it omits one. A confined process could
  previously make its own workspace unlistable with one `mkfifo`.

## [0.7.14] — 2026-10-14

Published by [release run 38597672533](https://github.com/beyond10x/substrate/actions/runs/38597672533)
from tagged commit `e74d6647e4f0cefc81292a1e9d0a723cefadeb8b`. All three artifacts were
keyless-signed and verified against `release.yml@refs/tags/0.7.14` by the release workflow, and
each tag resolved anonymously to its released digest:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.7.14` at `sha256:79f93a03f80e7e03a2d412ad3db1ce447a5ec30748be1ccc64940171a9ad2c62`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.18.0` at `sha256:0fc268003bcb02645759cb916f0790359598943c07fa3647320821f2375450ae`, annotated `development`, the byte-identical bundle 0.7.13 published, signed again with this release's identity.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.7.14` at `sha256:80c2c2679a9cc228bd438da312a0d9a4c7a49454a4d902761acdd8384e94422e`, development-only.

The [release notes](https://github.com/beyond10x/substrate/releases/tag/0.7.14) provide exact
signature verification commands and the successful 106-case delegated confinement record.

### Changed

- Exec admission rechecks the bubblewrap binary by its device, inode, size, nanosecond
  modification time and change time against the startup probe, and reads and hashes it only when
  one of them differs. A differing hash still refuses `exec.capability-stale`, metadata that cannot
  be read refuses the recheck, and a binary changed within two seconds before the probe is hashed
  at every recheck. The startup probe still hashes the whole binary.
- The event store no longer keeps `events_subject_sequence`, an index on the same columns as the
  `events` primary key; a new store does not create it and an existing store drops it on open.
- `scripts/delegated-lane.sh` takes the daemon binary's path from cargo's own build output, so the
  lane runs wherever cargo places its build directory.

### Fixed

- A workspace line patch applies its edits in line order, so every order of the same
  non-overlapping edit list writes the same bytes. An edit list that was not ascending could land
  edits on the wrong lines, or fail with `host.blocking-failed` from an out-of-range splice.
- Design documents 10 and 10a cite the sandbox argv, the egress refusal and the spawn barrier at
  the functions and lines where they are.

### Security

- `rustls` moves from 0.23.45 to 0.23.46, which fixes RUSTSEC-2026-0346, RUSTSEC-2026-0347,
  RUSTSEC-2026-0348 and RUSTSEC-2026-0349.

## [0.7.13] — 2026-10-11

Published by [release run 38280358137](https://github.com/beyond10x/substrate/actions/runs/38280358137)
from tagged commit `44e2505e31d32733fc997b84f76eeb42cce1dfc6`. All three artifacts were
keyless-signed and verified against `release.yml@refs/tags/0.7.13` by the release workflow, and
each tag resolved anonymously to its released digest:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.7.13` at `sha256:0de7bbdee8dd44b10ccbc3715b15b5551603033e566b29db9331f9f889932be0`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.18.0` at `sha256:0fc268003bcb02645759cb916f0790359598943c07fa3647320821f2375450ae`, annotated `development`, published for the first time.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.7.13` at `sha256:94de49281fe1916de21ff510270c53fc51d2d1193d04138fbba0ecf600c98f7b`, development-only.

The [release notes](https://github.com/beyond10x/substrate/releases/tag/0.7.13) provide exact
signature verification commands and the successful 106-case delegated confinement record.

### Added

- Development contract bundle `substrate-wire/0.18.0` (ADR 0032), preserving every earlier bundle's
  bytes. `exec.resource-usage.block_io` is a published boolean, and `io_read_bytes` and
  `io_write_bytes` are optional in a usage record. The daemon and the Rust SDK advertise
  `substrate-wire/0.18.0` with its inner manifest digest.
- A single host file can be admitted read-only (ADR 0033). The optional `read_only_files` start
  field, beside `read_only_roots`, binds each declared regular file read-only at its mount through
  a descriptor pinned at admission, which bubblewrap mounts and closes before the program starts;
  none of its host siblings becomes visible. Up to 16 files are
  admitted, the bound the new `exec.read-only-files` capability fact publishes. The applied
  confinement observation lists every bound file. A list over the bound, a non-canonical path (one
  carrying a NUL, over 4000 bytes, with a component over 255 bytes or over 64 components deep), a
  mount that collides with an owned mount, a declared root or another file, a duplicate mount, an
  absent path, a symlink in any component and a non-regular file are each refused by name before
  dispatch; a host that has not proved the mechanism refuses `exec.read-only-files-unserved`. The
  Rust SDK gains `read_only_file` on its exec and session builders. Bundle `0.18.0`, not yet
  released, carries the field, fact, observation and refusal set, and its advertised digest moves
  accordingly. The runtime vectors grow to 76 portable and 106 delegated cases.

### Changed

- A host whose delegation root lacks the `io` controller, such as a systemd-delegated user scope,
  now publishes `exec.resource-usage` with `block_io: false` and serves execution usage instead of
  refusing it `exec.metrics-unserved`. Its usage records and metrics samples omit both block I/O
  counters rather than reporting zero. `ResourceUsage::io_read_bytes` and `io_write_bytes` are now
  `Option<u64>`; a consumer that required them must tolerate their absence.
- The executable specification is pinned to ESS 0.59.0. The committed suite is regenerated in the
  `ess-conformance/34` format, and the store's conformance runner resolves the instance values of
  its `expect_event_values` steps.

### Fixed

- The MCP stdio journey checks the usage record's `wall_time_us`, the field it has always carried,
  instead of a `wall_ms` field it never had; the check ran for the first time on a host without `io`.
- A `read_only_roots` host path or mount carrying a NUL byte is refused by the lexical check as
  `exec.read-only-root-invalid`, rather than by whatever filesystem or spawn step met it later.

### Security

- A read-only or scoped workspace (ADR 0023) no longer hands its pinned root descriptor to the
  confined program. Bubblewrap was given `/proc/self/fd/<n>` as a path, so the descriptor stayed
  open in the program, which could reopen it for writing on the host's writable mount and write
  anywhere in a workspace it was granted read-only, or outside its writable subtrees. This was
  present in every release since `0.4.0`. The workspace descriptors are now bound with
  `--ro-bind-fd` and `--bind-fd`, which close them before the program starts, and the scoped-write
  probe withholds `exec.workspace-scoped-write` unless it finds no such descriptor in the program.
- A secret slot declared at a driver-owned descriptor number could replace the seccomp program or
  the launch barrier (or, with an egress aperture, the info pipe) that bubblewrap consumes: a slot
  on the seccomp descriptor was installed as the filter, so the program ran without Substrate's
  profile, and a slot on the barrier released bubblewrap before the cgroup attach. Driver
  descriptors now sit above the slot range, close-on-exec in the daemon and inherited only by the
  one bubblewrap child, and a start in which any of them lies in the slot range is refused before
  the spawn.

## [0.7.12] — 2026-10-10

Published by [release run 38003936799](https://github.com/beyond10x/substrate/actions/runs/38003936799)
from tagged commit `7d268e59262aaa03bb836d9605a77a887b010816`. All three artifacts were
keyless-signed and verified against `release.yml@refs/tags/0.7.12` by the release workflow, and
each tag resolved anonymously to its released digest:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.7.12` at `sha256:e7f34d46c4a57f14bf3b4043ba48b752cbab106aab983188dfff7e9f3676fb9b`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.17.0` at `sha256:90f047b346a9f35460644521775637dc046228159a426608f6ec5cb71292d8ac`, annotated `development`, byte-identical to 0.7.11's.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.7.12` at `sha256:d82bc5eb62567b383d482e871cd7759d2aa2843d1bc88b3a1d0fd518de3ccd67`, development-only.

The [release notes](https://github.com/beyond10x/substrate/releases/tag/0.7.12) provide exact
signature verification commands and the successful 97-case delegated confinement record.

### Added

- Running Git in a linked worktree: declaring the repository's Git common directory as a read-only root at its own host path lets `git status` and `git log` run inside an exec, while writes to the common directory stay refused; documented under *Confinement and refusal*, proved by delegated host cases.
- The exec CPU ceiling is configurable: `HostConfig::exec_cpu_cores` and the daemon's `--exec-cpu-cores N` (default 1, today's one-core clamp) cap an exec's derived `cpu.max` at N cores; 0 or more than the usable CPUs is refused at startup as `config.exec-cpu-cores-invalid`.

### Changed

- Egress-aperture run state no longer goes into the workspace root: `HostConfig::aperture_root` (default `<workspace_root>/.substrate-apertures`) is created only when an aperture is declared, and the daemon keeps it beside its state database as `<state>.apertures`.

## [0.7.11] — 2026-10-08

Published by [release run 37821762900](https://github.com/beyond10x/substrate/actions/runs/37821762900)
from tagged commit `7772fd7867b86883d1fd60767e2f07e4dd30324b`. All three artifacts were
keyless-signed and verified against `release.yml@refs/tags/0.7.11` and anonymously retrieved
before announcement:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.7.11` at `sha256:09e322c2510be8f612a32995d133c245984f20eb43139a6031593439061ce2ad`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.17.0` at `sha256:90f047b346a9f35460644521775637dc046228159a426608f6ec5cb71292d8ac`, annotated `development`, byte-identical to 0.7.10's.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.7.11` at `sha256:5c020f033450821147d9a697badf9525244c9e4d7bbfb14133aaf72061907e01`, development-only.

The [release notes](https://github.com/beyond10x/substrate/releases/tag/0.7.11) provide exact
signature verification commands and the successful 97-case delegated confinement record.

### Added

- The documentation build publishes `.well-known/b10x-routes.json`: every route of the project site
  with its rendered anchor IDs, at the built commit. The organization Website uses it to redirect
  the former `/docs/substrate/` pages to `/substrate/docs/`.

## [0.7.10] — 2026-10-03

Published by [release recovery run 37077554387](https://github.com/beyond10x/substrate/actions/runs/37077554387)
from tagged commit `65304edf6ebdf4a95f9c2c6138b0c20ea47d157e`. All three artifacts were
keyless-signed and verified against `release.yml@refs/heads/main`, the protected-main recovery
workflow identity, and anonymously retrieved before announcement:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.7.10` at `sha256:90469e101c828c7e88fbf1e98c63ec82b9b010e022cbe8432bfc0619c38d1511`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.17.0` at `sha256:90f047b346a9f35460644521775637dc046228159a426608f6ec5cb71292d8ac`, annotated `development`.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.7.10` at `sha256:d84ac8303aa465653ad9caddc18400c06b11b364b2a30b5780c9fb9fc80c0696`, development-only.

The [release notes](https://github.com/beyond10x/substrate/releases/tag/0.7.10) provide exact
signature verification commands and the successful 97-case delegated confinement record.
The initial publication attempt encountered a GitHub OIDC token timeout; recovery retained the
same immutable tag and source revision.

### Fixed

- Live PTY and pipe output now waits up to one second for a bounded queue slot, so an
  active consumer can drain a terminal redraw burst without immediate cancellation.
  A stalled consumer still receives `session.output-backpressure`; queue capacity,
  byte ceilings, cancellation cleanup and unrecorded capture guarantees are unchanged.

## [0.7.9] — 2026-10-02

Published by [release run 37053941591](https://github.com/beyond10x/substrate/actions/runs/37053941591).
All three artifacts were keyless-signed, verified against the exact tagged workflow identity,
and anonymously retrieved before announcement:

- Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.7.9` at `sha256:42246a57457c9b548d0270f51d78c9fd4f9c4d8ba81ad33c99d19ddffa99bf6a`.
- Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.17.0` at `sha256:90f047b346a9f35460644521775637dc046228159a426608f6ec5cb71292d8ac`, annotated `development`.
- Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.7.9` at `sha256:c1f5cb19369ea32e38ab87e0e844f9de7eacf1758292df52397b0fc82b842682`, development-only.

The [release notes](https://github.com/beyond10x/substrate/releases/tag/0.7.9) provide exact
`cosign verify` commands and the delegated confinement record for the tagged commit.

### Added

- Policy-controlled unrecorded PTY and pipe sessions through the public Rust SDK.
  Recording remains the default; deployment policy must explicitly admit unrecorded
  capture. Live output retains finite byte, frame, queue and attachment bounds.
- Content-free byte accounting, named capture refusals and explicit no-replay output
  queries. The store rejects unrecorded payload writes and capture-mode changes before SQL.
- Development contract bundle `substrate-wire/0.17.0`, preserving earlier bundle bytes.
- A standalone project documentation site, AEP v5 planning store and initial ESS ledger
  and capture-selection projections.

### Verification

- Production canaries cover PTY and pipes through success, child failure, cancellation,
  expiry, output/backpressure limits, disconnect, persistence failure and restart. Live
  database, WAL and diagnostic-log scans include recording-enabled controls.
- Live resource-measurement assertions require a host advertising the complete counter
  capability; the development workstation lacks delegated `io.stat`. See the
  [implementation evidence](.engineering/reports/issue-112-unrecorded-streaming.md).

## [0.7.8] — 2026-09-25

### Security

- `rustls` is 0.23.45, taking the fix for
  [RUSTSEC-2026-0285](https://rustsec.org/advisories/RUSTSEC-2026-0285.html); `THIRD_PARTY_LICENSES.html`
  is regenerated for that revision.

### Added

- A release requires a **recorded delegated confinement-lane run for the tagged commit**.
  `release.yml` reads a `Confinement-lane: <source-sha> <case-count> <RFC 3339 UTC>` line from the
  annotated tag's own message, or from the `confinement_evidence` recovery-dispatch input, and
  refuses a record that names another commit, a case count other than the `DELEGATED_CASES` the
  tagged source declares, or a timestamp that is not an RFC 3339 UTC instant. It records a local
  run; it does not execute the lane in CI.
- [ADR 0006](adr/0006-substrate-publishes-its-own-contract-bundle.md) records why Substrate
  publishes and keyless-signs its own development contract bundle.
- `cargo xtask quota-lane` runs the seven `#[ignore]`d `real_quota_*` cases in
  `crates/substrate-host/src/git/quota_tests.rs`, selecting each with `--ignored --exact` and
  requiring the harness's own `1 passed` for it. With `SUBSTRATE_TEST_QUOTA_ROOT` or
  `SUBSTRATE_TEST_PROJECT_QUOTA_IDS` missing, malformed, offering fewer than 128 identities, or
  backed by a mount carrying neither `prjquota` nor `pquota`, it **refuses by name and exits 1**,
  listing each missing prerequisite and every case that did not run. `--inventory` prints that
  statement and runs nothing.
- `cargo xtask check-packages` asserts the two dependency invariants — no Flux crate and no
  dependency resolved from a `beyond10x` Git repository — across every dependency table of every
  workspace manifest, with refusal tests.

### Changed

- `AGENTS.md`, `README.md`, `ROADMAP.md` and `STATUS.md` describe 0.7.7, the repository rules that
  exist — including ruleset `main-requires-the-full-gate` (id 23425552), which requires the `Full
  gate` check on `main` — and the embedded seam.
- `README.md` § *Status* points at
  [ADR 0006](adr/0006-substrate-publishes-its-own-contract-bundle.md) § *Addendum* for why bytes
  annotated `development` are signed, digest-pinned and write-once at all.

### Fixed

- `b10x-substrate-host` compiles for `aarch64-unknown-linux-gnu`
  ([#109](https://github.com/beyond10x/substrate/issues/109)). The loopback readiness probe in
  `crates/substrate-host/src/egress.rs` wrote the interface name into `ifreq::ifr_name` with
  `u8::cast_signed`, which assumes `c_char` is `i8`; on aarch64 Linux it is `u8`. The bytes are now
  converted with `c_char::from_ne_bytes`, which holds for either signedness.

- The real project-quota cases had no owner: neither `scripts/gate.sh` nor
  `scripts/delegated-lane.sh` passed `--ignored`, no workflow or `xtask` verb did either, and they
  are outside `DELEGATED_CASES`, so the release confinement-lane record never covered them.
  Provisioning the filesystem would have changed nothing, because no script would have run them
  even then — the only recorded execution is a hand-typed `docker exec` against a quota-lab image
  on 2026-09-05. `cargo xtask quota-lane` is that invocation made repeatable, and
  `scripts/delegated-lane.sh` now closes with `cargo xtask quota-lane --inventory`, which names the
  cases it did not run so a green delegated lane cannot be read as covering them.
- `scripts/delegated-lane.sh` resolves the shipped daemon under `CARGO_TARGET_DIR` rather than a
  hardcoded `${PWD}/target/debug/substrate-daemon`, and refuses by name when the build left no
  executable there. With an external build directory set — which a machine that shares one build
  directory across a repository's worktrees does — the two `b10x-substrate-sdk` delegated cases
  failed with `Startup("No such file or directory (os error 2)")`, which reads as a daemon defect
  rather than a missing build artefact.

## [0.7.7] — 2026-09-10

### Fixed

- Leave Git metadata untouched during host startup, Git-only observations and workspace
  destruction when no Git sources are configured.

### Changed

- The documentation website consumes `@beyond10x/docs-system` at the exact revision
  `86cd6c6efd02184c51a37e80012ffe9d3f77d40a`, release 0.7.0, in `website/package.json` and
  `website/package-lock.json`. The published documentation bundle and Pages delivery workflows keep
  their own catalog-owned pins and are unchanged.

## [0.7.6] — 2026-09-06

Published by [release run 34051681656](https://github.com/beyond10x/substrate/actions/runs/34051681656).
The workflow verified keyless signatures before announcement:

- daemon: `sha256:2ffe9021c9f498cda8d08e5b7438f0e3ca2bc371bdb1bf467e18ab7403073170`
- disposable MCP: `sha256:61b08d32b1c2e365c7466113c87334ae99b269716f3a469626134abf1ea580a2`
- development wire bundle 0.16.0: `sha256:4c4e57a1b2427cb004a05cb475c1193e979777c5c79d9a9505ba5facbe10daf7`

### Added

- Opt-in container execution bootstrap with a private cgroup delegation, protected enclosing
  limits, permanent non-root transition and an init process that reaps sandbox descendants.
- Versioned AppArmor and seccomp profiles with a separate immutable node-profile installer.
- Packaged non-setuid bubblewrap and shell tools for the existing confined host execution floor,
  plus a public-SDK container check for file bytes, PTY input/resize, observed resource usage and
  complete process-tree cleanup. Ordinary and quota daemon entrypoints remain available.

## [0.7.5] — 2026-09-05

Published by [release run 33994751338](https://github.com/beyond10x/substrate/actions/runs/33994751338).
The workflow verified keyless signatures before announcement:

- daemon: `sha256:e69032ec391a7e2cea57ff46465e2c2af2b413795174a173ac8c6d76d4f11e0c`
- disposable MCP: `sha256:ba0bfd9ea73abb3111dc95fd5a6ff998723db5a19e14c581e783de080431cd5f`
- development wire bundle 0.16.0: `sha256:4c4e57a1b2427cb004a05cb475c1193e979777c5c79d9a9505ba5facbe10daf7`

### Fixed

- Return and persist fresh kernel storage usage from workspace observations. Preserve admitted
  quota limits, lifecycle, labels and lease authority, and reject older usage observations.

## [0.7.4] — 2026-09-05

Published by [release run 33991484686](https://github.com/beyond10x/substrate/actions/runs/33991484686).
The workflow verified keyless signatures before announcement:

- daemon: `sha256:7f3213a766f3b734a306e374cbcfb37b48a4b577348d9a3142c9c21bed76308f`
- disposable MCP: `sha256:72d160135447d965b0abf6ee5632c8b85fb3a390168f2a1c9abb77d0d06b4a07`
- development wire bundle 0.16.0: `sha256:4c4e57a1b2427cb004a05cb475c1193e979777c5c79d9a9505ba5facbe10daf7`

### Fixed

- Attach hard byte and inode quotas before Git initialization or network materialization. Keep
  quota identity and allocator ownership through atomic installation, report kernel storage usage,
  and release allocations only after failed, cancelled or destroyed workspaces are absent with
  zero accounted usage. Enforced-filesystem regressions cover quota exhaustion, concurrent
  workspaces, restart recovery, installation conflicts and identity reuse.
- Provide an explicit, byte-identical `substrate-daemon-quota` image executable with only
  `cap_sys_admin=ep` so non-root quota startup retains the delegated permission. The ordinary
  entrypoint remains unprivileged. Release validation checks final-image metadata and the actual
  daemon and worker capability sets before publication or recovery reuse.

### Changed

- Connect the public handbook around one workspace and bounded command, with subsystem diagrams,
  explicit model/event coverage and contract derivation, corrected Git and release availability,
  and runnable examples with checked responses, distinct operation IDs and bounded polling.

## [0.7.3] — 2026-09-05

### Changed

- Require Git Smart HTTP protocol v2 for Connector-authorized materialization, request only the
  selected branch and exact commit, and retain the configured 50-commit shallow history. Discovery,
  ref lookup and fetch reuse one HTTPS connection without persisting source credentials.
- Combine durable file synchronization and storage accounting in one bounded traversal before
  atomic workspace installation.
- Reuse bounded HTTPS connections in the Rust SDK. The additive `RemoteEndpoint` factory shares
  TLS configuration across callers while obtaining and verifying each request's current authority;
  terminal exporter binding and the development wire bundle remain unchanged.

## [0.7.2] — 2026-09-05

### Fixed

- Ship the zlib runtime library required by the exact daemon and disposable-MCP binaries in both
  distroless image targets. The release image now starts instead of failing at the dynamic loader
  with a missing `libz.so.1`.

## [0.7.1] — 2026-09-05

### Added

- Configured, segment-bounded HTTPS Git sources now materialize one normal working tree at the
  provider-selected branch's exact commit. Connector authority is transient and redacted; checkout
  is bounded, fsynced and atomically installed; `.git` remains usable by confined terminals but is
  hidden from file and tree APIs.
- The Rust SDK now exposes bounded baseline-file and path-sorted change-set observations against a
  host-private immutable materialization commit.
- Development contract bundle `0.16.0` succeeds `0.15.0` additively with two Git observation routes,
  the closed Git source request shape and conditional `workspace.git` capability, at inner
  `bundle.json` SHA-256 `cee5845cf425885bdae3be6f59cb9e39ce342df065a01ae65eaae24ad2f29b41`.

## [0.7.0] — 2026-09-04

Daemon image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.7.0` at
`sha256:62ad44f814a4cae4f95b826aaad69f5205f1d16a46e98700b96efe1b3a8a5f51`, keyless-signed;
verify with `cosign verify`.

Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.7.0` at
`sha256:56265329568f4f3eebb0559f35dc61b6fa6501d0facf626362fac6573989797a`, development-only and
keyless-signed; verify with `cosign verify`.

Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.15.0` at
`sha256:ba95171e3a05d7917e4083759107132ad6fb707003e791e15b47d9fb20424ac8`, annotated
`development`, keyless-signed; verify with `cosign verify`. Publication, digest pinning and a
verified signature do not make the development contract stable. **The digest is the one `0.5.0` and
`0.6.0` published**: two waves of confinement work changed no byte of a released bundle, which is
invariant 6 holding, and the workflow re-signed the identical layout with this release's own
workflow identity rather than replacing the tag.

Second security wave over the 2026-09-03 whole-repository review. Every remaining severity D and H
finding is closed, and two live sandbox escapes were found and closed along the way.

### Security

- **A confined process can no longer reach another sandbox or the host through an unconfined socket
  family.** The four-family shortlist is replaced by a survey of all 46 families across seven socket
  types, measured from inside a real admitted exec, asking two questions of each: can data cross to
  a mutually-isolated sibling, and does opening it mutate host-global state. The denied set is
  three to ten — `AF_UNIX`, `AF_VSOCK`, `AF_QIPCRTR`, `AF_ALG`, `AF_RDS`, `AF_PPPOX`, `AF_KCM`,
  `AF_SMC`, `AF_MCTP`, `AF_PACKET`.
  - `AF_VSOCK` was review finding 7, filed *inferred, not tested*. It was measured: a socket opened
    inside a confined exec with the network namespace holding, and reached `connect()`.
  - `AF_QIPCRTR` carried a datagram between two mutually-isolated sandboxes, each with a fresh
    network and user namespace, while `AF_UNIX`, `AF_INET` and `AF_INET6` all failed across the same
    boundary.
  - `AF_ALG` let a confined process name an algorithm and have the host load the implementation into
    its single global module table, where it persists after the sandbox exits and a sibling sandbox
    observes it through the non-namespaced `/proc/modules`.
  - `AF_INET`, `AF_INET6` and `AF_NETLINK` autoload too and are recorded as accepted residuals:
    refusing them removes the egress aperture and name resolution.
- **An exec that crosses its memory bound leaves no process in its cgroup.** The exec cgroup set
  `pids.max`, `memory.max`, `memory.swap.max` and `cpu.max` but not `memory.oom.group`, so an OOM
  killed one process and the rest of the tree continued (review finding 8).
- **An upgraded WebSocket stays inside the transport connection budget.** The per-uid and global
  permit was released the moment an upgrade succeeded, so the socket ran in a task the budget no
  longer counted, at all three listeners (review finding 4).

### Changed

- Workspace lease cleanup reads exec ids and states without their output blobs. It previously loaded
  every exec row of the workspace including `stdout` and `stderr` — 2048 execs at 2 MiB each is
  4 GiB in one sweep (review finding 5).
- A transport slot is now held for an upgraded stream's lifetime — one hour — rather than the
  transport's five minutes. This is the intent of finding 4's fix and it is recorded rather than
  hidden; `story:transport-admission-and-stream-lifetime-disagree` carries the design question it
  opens.
- The seccomp jump chain is generated from the family table rather than hand-written, because an
  off-by-one in hand-counted BPF offsets does not fail closed.
- `docs/design/08-phase-3-closure-invariants.md` no longer states that the local HTTP transport
  disables keep-alive. It has set it true since `a9f234b`, with no record of the change.

## [0.6.0] — 2026-09-04

Daemon image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.6.0` at
`sha256:55a080c8b65c977ba6031d15ad7a336f49b4175266ea40b8bf10151ad822a711`, keyless-signed;
verify with `cosign verify`.

Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.6.0` at
`sha256:c7a189a389d5760780f3329a0b3d8470e5eaf1247cd6fc6ecfdad170e10c0fbc`, development-only and
keyless-signed; verify with `cosign verify`.

Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.15.0` at
`sha256:ba95171e3a05d7917e4083759107132ad6fb707003e791e15b47d9fb20424ac8`, annotated
`development`, keyless-signed; verify with `cosign verify`. Publication, digest pinning and a
verified signature do not make the development contract stable. **The digest is the one `0.5.0`
published**: this release changed no byte of a released bundle, which is invariant 6 holding, and
the workflow re-signed the identical layout with this release's own workflow identity rather than
replacing the tag.

Security wave over the 2026-09-03 whole-repository review. Three review findings closed, and three
pre-existing defects on the same routes that no story had named.

`0.5.1` was prepared and never tagged; its change is listed below and ships inside this release.

### Security

- Confined processes can no longer nest user namespaces. Every bubblewrap argv the host builds
  carries `--disable-userns`, spliced from one constant and asserted on the argv as built rather
  than on the source text. The probe additionally passes `--assert-userns-disabled`, so a
  bubblewrap that cannot prove a non-nestable user namespace leaves the exec facts **absent**
  rather than serving a quieter sandbox.
- `GET /v1/metrics/stream` carries a permit, a lifetime and frame bounds. It was previously
  unbounded: one authenticated uid could open as many streams as the kernel allowed, each writing
  to SQLite once a second for up to the 24 h exec timeout.
- A claimed session whose WebSocket upgrade never completes is terminated rather than left running
  unattached until its lease expires. An abortive client close reaches this path; an ordinary close
  was already handled.
- An attachment permit that cannot prove its containment kill no longer forgets a global slot for
  the life of the process. Thirty-two such disconnects previously left the daemon serving no
  attachments at all while reporting a retriable `exhausted` capacity.

### Changed

- Metrics streams are capped at 4 per subject and 64 per deployment; one more is refused `429` with
  `metrics.stream-capacity`. A client control-frame flood is closed `1008` and a data frame `1003`,
  matching the event stream. Two bounds still end the connection without naming themselves — the
  1 h lifetime and an oversized client frame — and the deployment guide now says so.
- The metrics stream samples once per second, as its released capability predicate
  `sample_interval_ms: 1000` and both guides have always advertised. It previously delivered a
  sample every two seconds when the client was silent, and every second when it was not.

### Fixed

- Atomic workspace file replacements preserve whether an existing regular file is executable,
  preventing editor saves and guarded patches from silently stripping executable mode. *(prepared
  as 0.5.1)*

## [0.5.1] — 2026-09-03

### Changed

- Atomic workspace file replacements preserve whether an existing regular file is executable,
  preventing editor saves and guarded patches from silently stripping executable mode.

## [0.5.0] — 2026-09-01

Daemon image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.5.0` at
`sha256:5dc8a1a6b61c9b652817c0ae54a4504c23bf781a6fed3cb7617e535bf7c9e786`, keyless-signed;
verify with `cosign verify`.

Disposable MCP image: `ghcr.io/beyond10x/b10x-substrate-mcp:0.5.0` at
`sha256:3fc28533df606b1db8d5583c3f4288551393ecf15c293c7815bfe8f599976316`, development-only and
keyless-signed; verify with `cosign verify`.

Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.15.0` at
`sha256:ba95171e3a05d7917e4083759107132ad6fb707003e791e15b47d9fb20424ac8`, annotated
`development`, keyless-signed; verify with `cosign verify`. Publication, digest pinning and a
verified signature do not make the development contract stable.

### Added

- **Hosted raw-pipe attachment authority is one-use and TLS-channel-bound.** A scoped hosted client
  mints at most four 60-second authorities for a ready session, binds each to an Ed25519 public key,
  and proves the accepting TLS 1.3 exporter in the WebSocket upgrade. Substrate stores only the
  bearer verifier and atomically redeems it with the single attachment claim; absent, expired,
  replayed and unbound attempts are named refusals. Unix attachments retain kernel-credential
  authority, while development TCP serves neither start, mint nor attach.
- **Production HTTPS/WSS requests use current Identity authority.** The TLS listener resolves one
  five-minute opaque access credential over direct, explicitly rooted HTTPS for exact audience
  `urn:b10x:substrate`, validates the closed authority document, derives a tenant-bound subject and
  enforces `observe`, `workspaces` or `exec` before handler dispatch. Missing, invalid,
  under-scoped and unavailable authority fail closed by four named refusals; revocation applies on
  the next request because no authority is cached.
- **A disposable local MCP test adapter drives Substrate through the public SDK.** The private
  `substrate-mcp` binary owns one fresh linked daemon, exposes a bounded closed stdio tool/resource
  surface, preserves caller operation ids and exact refusals, and performs ordered exec/workspace/
  daemon cleanup. Portable, delegated and real Codex clean-room journeys prove the surface; a new
  repository gate keeps the crate private, SDK-only and free of remote or unbounded MCP transports.
- **The public Rust SDK covers the promoted development contract.** It now exposes guarded v2 file
  operations, bounded directory/tree and exec-output pages, reconciliation snapshots, PTY start and
  resize, metrics pull and stream, complete session observations, exact optional capability facts,
  serializable observations, public request bounds and caller-supplied operation ids for every
  mutation.
- **The Rust SDK connects to production HTTPS/WSS without ambient trust.** Remote mode requires an
  exact HTTPS origin, a bounded PEM root bundle, an expected DNS identity and an asynchronous
  short-lived Identity token provider. HTTP, event and metrics streams, and proof-bound session
  attachments share TLS 1.3 and exact contract verification. One named authentication failure can
  refresh authority without replacing an operation id; ambiguous mutation recovery retains the
  original request bytes, and every session reconnect mints a fresh one-use channel authority.

### Changed

- **Rust crates are source-distributed and cannot be published accidentally.** All workspace
  packages now set `publish = false`; `cargo xtask check-packages` refuses any publishable member
  while retaining fixed runtime package names, exact internal edges, SPDX metadata, READMEs and
  public documentation targets. Consumers use a path or exact Git revision. Releases remain signed
  GitHub/GHCR artifacts and require no crates.io credential or docs.rs claim (ADR 0030).
- **Session HTTP routes are now `/v1/sessions`, with no legacy alias.** The daemon and Rust SDK
  claim development contract `substrate-wire/0.15.0` and inner `bundle.json` digest
  `c0a6f82601debdca988f6c3cf93b89ebb7d086b8c9f74b4b7c9fb17d664357b3` together. Its direct
  predecessor is 0.14.0; it replaces exactly eight `/v1/pipe-sessions` route addresses, preserves
  all 26 non-session addresses and every operation id, and retains the hosted attachment-authority
  semantics added in 0.14.0. This is a deliberate pre-1.0 break. Its separately signed OCI
  distribution is 0.15.0 at
  `sha256:ba95171e3a05d7917e4083759107132ad6fb707003e791e15b47d9fb20424ac8`. The clean-room shipped-
  binary lane checks the pair on every HTTP response and WebSocket route probe, while SDK fixtures
  reject missing, older, unknown and wrong-digest claims before serving an operation. The bundle
  remains development, not stable.

### Fixed

- **Orderly daemon shutdown quiesces every owned process tree before the runtime exits.** Unix and
  TCP connection tasks are owned and drained, the driver shutdown contract is mandatory, and the
  delegated SDK lane proves that both an active PTY workload and its exact exec cgroup are absent
  before managed-daemon shutdown returns. Kill or wait errors retain the managed child and temporary
  root for retry or drop cleanup.
- WebSocket upgrade refusals retain their typed refusal body and contract headers instead of
  collapsing into a transport string.

- **Release recovery inspects the remote OCI manifest, not its descriptor.** Registry descriptors
  carry digest, media type and size while the required development/version annotations live in the
  manifest content. A failed eligible tag can be resumed explicitly from the protected-main
  workflow without moving the tag or publishing from an unreviewed workflow ref.
- Corrected the `0.4.0` entry's frozen `0.12.0` lineage: its compatibility block names `0.10.0`,
  preserves 31 routes and adds two. The gate now additionally proves that it preserves the complete
  `0.11.0` route declarations and retains that bundle's quota and metrics behavior before the
  daemon advertises it (`atlas/architecture/adr/0019-substrate-contract-release-and-conformance.md`).

## [0.4.2] — 2026-09-01

Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.4.2` at
`sha256:1aac0c63c1f1e7dae2dff8f1f20a06b4d7f5461b61bb172b4a8a3f137cd2f6d1`, keyless-signed;
verify with `cosign verify`.

Contract bundle: `ghcr.io/beyond10x/b10x-substrate-wire:0.12.0` at
`sha256:dd901e848c821aca7d55f7b8cf5ee893e1d99a1428b348e32e7ed1045a375319`, annotated
`development`, keyless-signed; verify with `cosign verify`. Publication, digest pinning and a
verified signature do not make the development contract stable.

### Added

- **Production network control is server-authenticated TLS.** ADR 0024 fixes a distinct TLS 1.3
  HTTPS/WSS listener, explicit owner-safe key material, atomic certificate rotation, no forwarded-
  address trust and no client-certificate principal mapping. Hosted request identity remains a
  separate coordinated trust-envelope decision.

### Fixed

- **Contract-bundle publication proves the consumer path.** GHCR login uses the Actions actor, and
  post-publish bundle resolution runs without credentials with a bounded visibility-propagation
  retry. This lets a release reuse the exact write-once `0.12.0` bundle after proving its public
  digest instead of depending on the publisher credential's read behavior.

## [0.4.1] — 2026-09-01 (unpublished)

The annotated tag reached bundle upload, but its workflow refused before signing, daemon-image
publication or GitHub release announcement. The tag and the uploaded write-once bundle are retained;
`0.4.2` is the recovery release and never moves or overwrites either one.

### Added

- **Write-once OCI publication for the current development contract bundle.** An eligible release
  packages the explicitly pinned bundle with `cargo xtask package-bundle`, copies that exact
  manifest to `ghcr.io/beyond10x/b10x-substrate-wire:<bundle-version>`, checks the remote digest and
  `development` annotation, then keyless-signs and verifies it before the GitHub release is
  announced. Existing canonical tags are refused before publication and again immediately before
  upload. Protected `main` receives the observed digest through the workflow-emitted bot pull
  request stanza; no bundle digest is claimed before a release actually runs.

## [0.4.0] — 2026-09-01

### Added

- **Exact workspace write authority.** Exec and raw-pipe starts can retain the historical
  whole-workspace read/write mode, make the workspace read-only, or name a canonical set of
  writable subtrees. The driver refuses absence, aliases, overlaps and symlinks, proves the mount
  ordering before advertising it, and records the exact applied mode. The Rust SDK exposes this
  policy together with apertures, scratch, read-only roots, secret slots, capsules and exact
  resource measurements.
- **Contract bundle [`contracts/substrate-wire/0.12.0`](contracts/substrate-wire/0.12.0)**, an
  encoded successor to `0.10.0`, preserving 31 routes and carrying the two metrics routes already
  introduced by `0.11.0`, plus the request, capability and applied-confinement workspace-access
  shapes and an executable scoped-write vector. A separate promotion gate proves the complete
  `0.11.0` inventory and behavior survive the frozen non-adjacent compatibility block.

## [0.3.1] — 2026-09-01

Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.3.1` at
`sha256:48068ba167487fa84fe77e0acf7f8e3f556060f4d220a074d9b9f60f9af71ebf`, keyless-signed; verify
with `cosign verify`.

### Changed

- Updated `ed25519-dalek` to 3.0.0, `jsonschema` to 0.52.1, `tokio-tungstenite` to 0.30.0 and
  `ulid` to 3.0.0, refreshed every compatible transitive dependency and regenerated the
  deterministic third-party licence inventory. Dependabot now groups future Rust updates into one
  gateable rollup.

## [0.3.0] — 2026-08-31

Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.3.0` at
`sha256:9217023c2b21837e30d00e5d01cb4ac53095bb32df7b836fa2a514b2931a9902`, keyless-signed; verify
with `cosign verify`.

### Added

- **A public builder-oriented Rust SDK.** `b10x-substrate-sdk` verifies the daemon-advertised
  `substrate-wire/0.4.0` identity, exposes typed workspace, file, exec, raw-pipe, event, refusal and
  operation APIs, requires explicit execution bounds, and reconciles ambiguous mutations through
  the durable ledger under one operation id.
- **Managed daemon ownership without collapsing the process boundary.** The SDK can supervise an
  external binary or opt into a linked current-executable re-exec; both are separate authenticated
  child processes with readiness verification, parent-liveness shutdown, bounded diagnostics,
  graceful termination, force-kill fallback and reaping.
- **A closed Rust registry boundary.** Five `b10x-substrate-*` runtime packages carry exact 0.3.0
  internal edges, package READMEs and Apache-2.0 SPDX metadata. `cargo xtask check-packages` refuses any
  additional publishable workspace member and assembles every approved archive without adding a
  crates.io credential to GitHub.
- **Hard writable-storage ceilings and exact resource observations.** Workspaces and per-exec
  `/scratch` can request byte-and-inode project quotas when the operator delegates an exclusive
  range and the filesystem proves enforcement. Execs explicitly opt into exact live and terminal
  cgroup observations; no mean-memory estimate is manufactured.
- **Contract bundle [`contracts/substrate-wire/0.11.0`](contracts/substrate-wire/0.11.0)**, 260 files,
  an additive successor to `0.10.0`: `adds_routes: 2`, `preserves_routes: 31`. It adds
  `GET /v1/metrics`, a latest-wins WebSocket stream, quota requests, capability facts and usage
  schemas while leaving every earlier bundle byte untouched.
- **Practical public guides.** The Pages site now shows non-agent use cases and a terminal journey
  that runs an ordinary binary with process, memory, CPU, duration, disk, output and metrics bounds.

### Changed

- Updated the locked Rust dependency set to `base64` 0.23.1, `hyper` 1.11.1, `nix` 0.31.3,
  `rusqlite` 0.40.2 and `sha2` 0.11.0, with the deterministic third-party licence inventory
  regenerated from the resulting graph.

## [0.2.4] — 2026-08-31

Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.2.4` at `sha256:18b4bf966ffab38eb76801204dadfb413e898e5110272514accdf8d6e1ec083b`, keyless-signed; verify with `cosign verify`.

### Changed

- **Substrate is Apache-2.0.** Atlas ADR 0010 grants Apache-2.0 across all beyond10x-owned
  Substrate history without rewriting a frozen contract byte. The repository, public site and
  daemon image carry the licence and public security-reporting path; third-party material retains
  its own licence.
- **The public distribution is fail-closed.** GitHub secret and dependency protections, private
  vulnerability reporting, action SHA pinning, locked audit-clean website dependencies and
  deterministic third-party notices join the existing full-history and RustSec gates.

### Added

- **Contract bundle [`contracts/substrate-wire/0.9.0`](contracts/substrate-wire/0.9.0)**, an
  additive successor to `0.8.0`: `adds_routes: 5`, `preserves_routes: 26`. One operation registry
  now declares every served API major, the five existing v2 workspace byte-plane routes carry v2
  schemas and envelopes, and the preserved v1 file routes declare the catch-all path the daemon
  actually serves. Accepted as [ADR 0018](adr/0018-one-registry-declares-every-served-api-major.md).
- **Confinement and observation hardening.** Declared host roots cannot expose host IPC; delegated
  context is authenticated before replay lookup; reads stay bounded even when metadata is stale;
  aperture setup preserves its failing stage and errno; seccomp denies Unix sockets and
  `io_uring_setup`; aperture state is reconciled fail-closed; and live pipe-output backpressure is
  terminal rather than silently lossy. Accepted as [ADRs 0015–0017](adr/README.md).
- **Repository and release gates are fail-closed.** The gate now scans every reachable Git object
  for secrets, checks RustSec advisories and forbidden HTTP/2 dependencies, keeps bot credential
  validation in Rust, and checks all nine contract bundles. The release workflow tests the exact
  daemon binary extracted from the image before the one permitted push, refuses an existing tag
  image or release, and publishes its GitHub release only after signature verification and an
  anonymous image pull. Docker ignores local build and website dependency trees, reducing the
  measured review build context from 6.49 GB to 17 MB.
- **An egress aperture can carry a declared byte ceiling, and crossing it refuses the run by name.**
  `--egress-aperture <name>=<host>:<port>/tcp[/max=<size>]` bounds one run's
  `to_destination + from_destination` over that aperture; `<size>` is a decimal byte count with an
  optional binary suffix (`1048576`, `512KiB`, `64MiB`, `2GiB`) and never a decimal-power unit, and
  an unrecognised term is a startup error rather than an ignored one. The relay stops relaying at
  the ceiling, so the overshoot is at most one 16 KiB relay buffer per live relay; the parent's
  existing 1 ms supervision loop reads the same counters, ends the run and names the refusal.
  Accepted as [ADR 0014](adr/0014-apertures-carry-a-declared-byte-ceiling.md).
- **An exec observation can name the bound that ended it.** One optional `refusal` member carrying
  `class`, `code` and `message` beside the state that is already `cancelled`. The declared aperture
  byte ceiling — `exhausted` / `exec.aperture-byte-limit` — is its only user; a timeout and a CPU
  budget are unchanged.
- **A ceiling is deployment vocabulary, never request data.** A request carrying one is refused
  `exec.aperture-ceiling-in-request` at `sandbox.network.aperture`, told apart from
  `exec.aperture-destination-in-request` so a rejected escalation does not read as a schema typo.
- **Published and observed.** The `exec.egress-apertures` capability fact and the applied-aperture
  observation each gain an optional `max_bytes`, so `/v1/machine` answers how much this daemon could
  ever pass and a run states the ceiling it actually ran under beside the bytes that crossed.
- **Contract bundle [`contracts/substrate-wire/0.8.0`](contracts/substrate-wire/0.8.0)**, 228 files,
  an additive successor to `0.7.0`: `adds_routes: 0`, `preserves_routes: 26`. Every earlier bundle
  directory keeps its bytes, and `cargo xtask check-bundle 0.8.0` is in
  [`scripts/gate.sh`](scripts/gate.sh).

- **A pty is a second session mode, not a second session resource.** `POST /v1/pipe-sessions` takes
  `mode: "pty"` beside the `pipes` it already served, with a required initial `window` of 1–1000
  cells on each axis. The route family, the operation ids, the `ses_…` identity, the lease, the
  single attachment and the whole-tree cleanup are the ones a raw-pipe session already had; a
  `resize` frame joins the closed client vocabulary, bounded by the same cell rule and rated on the
  control window that already existed. There is no `close-input` on a terminal — a client ends
  input by sending the terminal's own end-of-file character as ordinary input bytes — and no
  `truncated`: reaching the declared output bound ends the session and names
  `session.output-limit` through the refusal field [ADR 0014](adr/0014-apertures-carry-a-declared-byte-ceiling.md)
  added. Decided in [ADR 0019](adr/0019-pty-is-a-second-session-mode.md).
- **`sessions.pty` is published only after a verified allocation.** A startup probe allocates a
  pair, makes it controlling inside a throwaway sandbox *after* bubblewrap's own `setsid`, and
  round-trips a window through the child's `TIOCGWINSZ` before and after a resize. Absent, every
  `mode: "pty"` request is refused `session.pty-unserved` (501, `unserved`) and **never** served as
  pipes; an allocation failure at start is `session.pty-exhausted` (429, `exhausted`, retriable).
  `--new-session` is not dropped to make a terminal work: that would weaken the confinement floor of
  every non-pty exec to serve one feature.
- **Session refusals are closed and actionable.** The bundle register names all 32 refusal codes,
  their arrival surface, class, status and retry fact; protocol-error frames use a closed typed
  vocabulary. The attachment-capacity path now reads the same per-code retry table as the register,
  so its HTTP response cannot contradict the published `retriable: false` decision.
- **Contract bundle [`contracts/substrate-wire/0.10.0`](contracts/substrate-wire/0.10.0)**, 251 files, an
  additive successor to `0.9.0`: `adds_routes: 0`, `preserves_routes: 31`. It adds the `mode` and
  `window` start fields, the `sessions.pty` fact, the served-modes capability document and
  `schemas/pty-channel-frame.json`. Every earlier bundle directory keeps its bytes, and
  `cargo xtask check-bundle 0.10.0` is in [`scripts/gate.sh`](scripts/gate.sh).

### Unchanged

- An aperture declared without the term behaves byte for byte as it did: no ceiling in the relay,
  no `max_bytes` on the fact or the observation, and no `refusal` on the run.
- A session start that names no `mode` is a raw-pipe session, byte for byte as before: the field
  defaults to `pipes`, so no existing client can be handed a terminal, and a `0.4.0` daemon refuses
  `mode: "pty"` as schema-invalid rather than quietly serving pipes.

## [0.2.3] — 2026-08-30

Image: `ghcr.io/beyond10x/b10x-substrate-daemon:0.2.3` at `sha256:ab10158266b579d705ce8422c7d2a6e783cde950d30e100f61ca6befc4d0beda`, keyless-signed; verify with `cosign verify`.

Three accepted ADRs implemented, and the gate's last Python removed. Additive throughout: no route
is removed or changed, and every earlier contract bundle keeps its bytes.

### Added

- **A tagged `main` publishes a signed, digest-pinned daemon image.**
  [`.github/workflows/release.yml`](.github/workflows/release.yml) triggers only on an annotated
  bare-version tag, refuses to build unless [`.github/workflows/gate.yml`](.github/workflows/gate.yml)
  has concluded `success` for that exact commit, builds the `Dockerfile` with `SOURCE_SHA` set to the
  tag's commit, pushes `ghcr.io/beyond10x/b10x-substrate-daemon:<version>`, signs it keylessly and
  runs `cosign verify` against the workflow identity **before** anything is announced. Only then does
  it create the GitHub release and write the digest under that version's heading here. A pre-release
  tag such as `0.2.2-rc.0` publishes nothing. `permissions` are `contents: read` at workflow level,
  with `packages: write` and `id-token: write` on the release job alone; every action is SHA-pinned;
  the release and the changelog commit are made by the b10x-bot App. No image is published yet — the
  workflow has never run. It needs no repository secret: the image push, the GitHub release and the
  changelog commit all use the run's own `GITHUB_TOKEN`, which cannot leave this repository.
  A signed daemon image does not make any wire contract bundle stable; the bundles under
  `contracts/substrate-wire/` remain development bundles.

- **An operation's ledger row carries the declared grant it ran under.** A start may present a
  signed delegated-context document; substrate verifies it and records `grant_ref` and
  `platform_principal` on the operation's ledger row and its `operation.*` events, so a reader can
  answer *which declared grant authorised this, on behalf of which platform principal* from
  substrate's own durable record. Accepted as
  [ADR 0011](adr/0011-delegated-context-and-grant-attribution.md).
- **Caller-written identity is never attribution.** Identity-shaped strings a caller may legitimately
  write — workspace labels are free-form and echoed verbatim — reach the resource and never the two
  attribution columns. Writing one into the request envelope is refused `request.schema-invalid`,
  not ignored quietly: the request union stays closed around `op`, `input` and the one signed
  member. Substrate verifies signature, issuer, exact audience, time window and binding to the
  authenticated subject, and it never evaluates the grant — connectors decides, substrate records.
- **The field is optional everywhere and costs a `0.6.0` client nothing.** `delegated_context` is a
  sibling of `op` and `input`, never a member of `input`, so it stays outside the canonical request
  hash: replaying the same `op` with a *fresh* context is the same operation and returns the
  original outcome. Absent, the serialized bytes are exactly what a `0.6.0` client sent.
- **Which service signs is configuration, not code.** A deployment declares
  `--delegated-context-key <kid>=<issuer>=<base64url>`; substrate holds a verifying key and never a
  signing key. Identity and connectors are both named relying parties (ADR 0011).
- **Contract bundle `contracts/substrate-wire/0.7.0`**, an additive successor to `0.6.0` carrying
  the optional `delegated_context` request member, the `grant_ref` and `platform_principal`
  ledger/event fields and the eight named refusals — `delegated-context.absent`, `.malformed`,
  `.unknown-key`, `.signature-invalid`, `.audience-mismatch`, `.subject-mismatch`, `.expired` and
  `.grant-conflict`. 224 files; every earlier bundle directory unchanged.

- **Destination-bound egress apertures.** A confined run can now reach exactly one
  operator-declared destination and nothing else. `--egress-aperture <name>=<host>:<port>/tcp`
  (repeatable) declares one; a start selects it **by name** — `sandbox.network: "aperture"` plus
  `sandbox.aperture: "<name>"` — and may never carry a destination, at any depth, in any field.
  Accepted as [ADR 0013](adr/0013-egress-apertures-are-declared-by-the-operator.md); the mechanism
  is the one [design 10a](docs/design/10a-egress-mechanism-spike.md) proved.
- **The mechanism keeps the kernel floor literally intact.** The sandbox still runs under
  `--unshare-net` with loopback and no other interface, no route and no resolver. What an aperture
  adds is one listening socket **inside that namespace**, created by a short-lived helper that joins
  the namespace bubblewrap created (through `ioctl(netns_fd, NS_GET_USERNS)`, and against the
  `child-pid` bubblewrap reports on `--info-fd` — not the bubblewrap pid, which lives in the host
  namespace) and handed back over `SCM_RIGHTS`. A per-run forwarder in the run's own cgroup dials
  the pinned address from the host namespace, one relay process per connection, and dies with the
  run. Everything else is still `ENETUNREACH`.
- **The capability fact `exec.egress-apertures`**, the declared names and their pinned destinations,
  published only after the mechanism was exercised in a throwaway sandbox at startup — never after
  reading configuration, and never by dialling a declared destination, which would make readiness
  somebody else's uptime. Absent otherwise: a start naming an aperture is then `unserved`.
- **The applied aperture is an observation**, not an echo: `applied.network` becomes
  `{mode, name, destination, mechanism, bytes}` on the aperture branch, where `destination` is the
  address the forwarder dialled and `bytes` is counted in the forwarder, the only thing that sees
  them. A run with no aperture still reports `"none"`.
- **DNS stays outside the aperture.** The daemon resolves each declared host once, at declaration,
  and pins the address for the process's lifetime. A run with an aperture is given a generated
  read-only `/etc/hosts` holding exactly the declared name mapped to loopback — the whole of `/etc`
  it ever gets — so a child uses the URL the operator declared and the forwarder is what answers.
- **`--ca-bundle <path>`**, optional. TLS crosses the aperture byte for byte, but a sandbox has no
  trust anchor because it has no `/etc`; where one is configured, each run gets a private read-only
  **snapshot** of it, so rotating the source cannot change what a running child already trusts.
  Absent and unverifiable, never present and unverified.
- **Contract bundle `contracts/substrate-wire/0.6.0`**, an additive successor to `0.5.0`
  (`preserves_routes: 26`, `adds_routes: 0`) carrying the `aperture` start field on exec and
  pipe-session start, the `exec.egress-apertures` fact, the applied-network object and seven
  conformance vectors. `cargo xtask check-bundle 0.6.0` is in the gate.

### Changed

- `network: "aperture"` **with a declared name** is now served where the mechanism verified. Without
  a name it answers exactly as before — `exec.network-unserved`, the refusal
  `contracts/substrate-wire/0.4.0/vectors/http/egress-unserved.json` froze — so no earlier vector
  changes shape.
- `AppliedNetwork` gains a variant, which breaks exhaustive matches in Rust consumers.
- The capability snapshot's configuration generation now covers declared apertures **whole**, name
  and destination. Unlike a secret slot, what is behind an aperture is exactly what a client is
  told, so changing it must invalidate every snapshot.

- **Sealed secret slots.** A confined process can now be handed an operator-declared credential
  without the value existing in any byte substrate can emit. `--secret-slot <name>=<path>` declares
  one; a start names `secret_slots: [{"slot": …, "fd": …}]` and the driver copies the declared bytes
  into an anonymous `memfd`, seals it with exactly `F_SEAL_WRITE|F_SEAL_SHRINK|F_SEAL_GROW|
  F_SEAL_SEAL`, verifies the read-back, places it at the declared descriptor with `dup2` in
  `pre_exec`, and closes its own copy the moment the child exists. The child finds the mapping — names
  and descriptors only — in `SUBSTRATE_SECRET_SLOTS`. Accepted as
  [ADR 0012](adr/0012-secret-slots-are-sealed-memfds.md).
- **The capability fact `secrets.slots`**, the sorted list of declared slot names, published only
  from a probe that proved sealing in-process and descriptor pass-through through a real bubblewrap
  child. Absent otherwise: a start naming a slot is then `unserved`, never delivered by weaker means.
- **The delegated clean-room lane proves the slot guarantee on the wire**, against the shipped
  binary rather than in process. A confined child reads its slot from the declared descriptor and
  returns a SHA-256 of the bytes; it reports `F_GET_SEALS` as the declared set, a write refused with
  `EPERM`, and a descriptor table of exactly `{0,1,2}` plus its slot; the value is found in no
  captured argv, shaped environment, stdout, stderr, event page, ledger row, applied record, refusal
  body or daemon diagnostic; and `/proc/<daemon>/fd` holds no slot `memfd` while the child is still
  running and has not yet read. `bash scripts/delegated-lane.sh` now counts 48 cases and the
  portable lane 31, where it asserts `exec.secret-slots-unserved` and
  `exec.secret-slot-descriptor-invalid`.
- **Contract bundle `contracts/substrate-wire/0.5.0`**, an additive successor to `0.4.0`
  (`preserves_routes: 26`, `adds_routes: 0`) carrying `secret_slots` on exec and pipe-session start,
  the `secrets.slots` fact, the applied-confinement slot record and six conformance vectors.
- **`cargo xtask check-bundle <version>`**, in the gate. It verifies a released bundle as the fixed
  point of its authored source, its manifest, its compatibility counts against both route
  inventories, and every JSON document's schema classification.

### Changed

- The `pre_exec` descriptor closure is one `close_range` per gap in the retained set rather than two
  fixed windows. With no slot declared the retained set is `{0,1,2,barrier}` and the gaps are exactly
  the two former windows, so behaviour without slots is unchanged.
- The capability snapshot's configuration generation now covers declared slot **names**. Adding or
  removing a slot moves the snapshot; rotating the material behind one moves nothing observable, so
  an operator can rotate a credential without invalidating an admitted operation.
- **The `secrets.slots` probe now observes the two properties it publishes a fact about.** Design 11
  § 5 requires a bubblewrap child reporting the probe descriptor at its declared number *with the
  same seals and nothing else above 2*; the probe checked neither, accepting any child whose stdout
  was the sentinel followed by `sealed` — so a descriptor sealed `F_SEAL_WRITE` alone, or one handed
  over beside leaked descriptors, published the capability. The child now reports the inode behind
  its declared number, the memfd's link, and every descriptor it holds; the parent compares the
  inode against the memory it staged, the seal word `F_GET_SEALS` reads off that inode against
  `F_SEAL_WRITE|F_SEAL_SHRINK|F_SEAL_GROW|F_SEAL_SEAL`, and the descriptor set against `{0,1,2}`
  plus the declared number. Any disagreement withholds `secrets.slots` (invariant 3), and nothing is
  compared against a substring of the child's output any more.

## [0.2.2] — 2026-08-30

One behavioural change, in what a workspace root may be called.

### Changed

- **A workspace root may be a directory the operator already owns.** A root name no longer has to
  carry the `ws_` prefix, only to be a single path component; containment was always `openat2`
  beneath the pinned root descriptor with symlinks refused, never the prefix. A harness can now run
  against your actual checkout — `harness`, `engineering-protocols` — instead of only a `ws_`-named
  scratch copy. Workspaces the server creates are still minted as `ws_…`.

## [0.2.1] — 2026-08-29

Documentation and distribution release. This release changes no runtime behavior, route, schema,
wire identifier, capability, or contract-bundle byte.

### Added

- A self-contained public Docusaurus site with a project-specific landing page, eight reader-facing
  documentation pages, responsive themes, a Substrate mark, and strict broken-link and
  broken-anchor gates.
- A GitHub Pages workflow that installs from the npm lockfile, type-checks, builds, uploads only
  `website/build`, and deploys the resulting artifact from `main`.
- A public-website working agreement that requires the Atlas `website-docs` skill and keeps
  internal designs, ADRs, plans, reviews, work logs, contributor status material, and source links
  out of the reader-facing site.

### Changed

- The repository is public under Atlas ADR 0003 after a full-history and working-tree credential
  scan found no leaks. Public visibility does not change the proprietary licence and does not make
  the development contract bundles stable.
- The workspace crate version is `0.2.1`.

## [0.2.0] — 2026-08-24

First release from the standalone repository. Substrate was extracted from the b10x monorepo
at `e01ea676` with full history on 2026-08-23; everything before the extraction is recorded in the
monorepo's own ledgers, and the version continues from the manifest it arrived with.

### Added

- **Declared host roots are mounted read-only** (ADR 0010). A root the operator names is bound
  `--ro-bind` into the confined tree, so a run can read a declared host tree and can never write
  through it.

### Changed

- The shared cargo cache mounts are `sharing=locked`, so parallel confined builds cannot corrupt
  one cache.
- This repository is the canonical Substrate home, with its own gate (`bash scripts/gate.sh`); the
  surface speaks as b10x and a fence keeps it that way, and links that escape the repository are
  pinned to the extraction baseline.
