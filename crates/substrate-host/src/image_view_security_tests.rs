//! Security review cases for a run on an unpacked tree (ADR 0055 decision 7, design 38 § 3.5 and
//! § 10, `AGENTS.md` § Safety envelope), beside the implementor's `image_view_tests`.
//!
//! Each case states one rule and holds it on the host driver, through its open, with the
//! driver's own store. The delegated cases need `SUBSTRATE_VECTORS_CGROUP_ROOT` naming a cgroup
//! v2 subtree this process is inside, `/usr/bin/bwrap`, a `cc` that links a static program and a
//! host whose confinement floor the driver proves. Without one of them each case prints
//! `ABSENT (<cause>)` and asserts nothing: absent, never reported as passed.

use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::AsFd as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use substrate_wire::{
    ExecEnvironment, ExecLimits, ExecStartInput, ExecState, NetworkMode, SandboxProfile,
};

use crate::image::test_archive::{Tar, digest};
use crate::image::view::{ImageView, shadowed_names};
use crate::image::{
    IMAGE_ARCHIVE_UNSERVED, IMAGE_DIGEST_INVALID, IMAGE_ENV_PWD_UNSERVED,
    IMAGE_EXEC_LISTS_UNSERVED, IMAGE_MOUNT_TARGET_ABSENT, IMAGE_NOT_FOUND,
    IMAGE_VIEW_ENTRIES_EXCEEDED, ImageStore, MAX_IMAGE_VIEW_ENTRIES,
};
use crate::{DispatchOutcome, Driver as _, DriverError, HostConfig, HostDriver};

/// The program each case puts in its image's `/bin`. One verb per call; each line it prints
/// names what the call answered, `rc=-1 errno=<n>` or `rc=0 errno=0`.
const PROGRAM: &str = r#"
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>

static int report(const char *what, const char *path, int rc) {
    int saved = errno;
    printf("%s %s rc=%d errno=%d\n", what, path, rc < 0 ? -1 : 0, rc < 0 ? saved : 0);
    return 0;
}

static void descriptors(const char *who) {
    char directory[64];
    snprintf(directory, sizeof directory, "/proc/%s/fd", who);
    DIR *listing = opendir(directory);
    if (!listing) { printf("fds %s unreadable errno=%d\n", who, errno); return; }
    int own = dirfd(listing);
    struct dirent *entry;
    while ((entry = readdir(listing))) {
        if (entry->d_name[0] < '0' || entry->d_name[0] > '9') continue;
        if (!strcmp(who, "self") && atoi(entry->d_name) == own) continue;
        char path[128];
        snprintf(path, sizeof path, "%s/%s", directory, entry->d_name);
        char target[PATH_MAX];
        ssize_t length = readlink(path, target, sizeof target - 1);
        target[length < 0 ? 0 : length] = 0;
        struct stat s;
        if (stat(path, &s) != 0) {
            printf("fd %s %s unreadable errno=%d target=%s\n", who, entry->d_name, errno, target);
            continue;
        }
        printf("fd %s %s dev=%lu ino=%lu mode=%o target=%s\n", who, entry->d_name,
               (unsigned long)s.st_dev, (unsigned long)s.st_ino, s.st_mode, target);
    }
    closedir(listing);
}

int main(int argc, char **argv) {
    if (argc < 2) return 2;
    const char *verb = argv[1];
    if (!strcmp(verb, "cat") && argc == 3) {
        int fd = open(argv[2], O_RDONLY);
        if (fd < 0) { printf("open errno=%d\n", errno); return 3; }
        char buffer[4096];
        ssize_t n;
        while ((n = read(fd, buffer, sizeof buffer)) > 0) fwrite(buffer, 1, (size_t)n, stdout);
        return 0;
    }
    if (!strcmp(verb, "stat") && argc >= 3) {
        for (int i = 2; i < argc; i++) { struct stat s; report("stat", argv[i], stat(argv[i], &s)); }
        return 0;
    }
    if (!strcmp(verb, "readlink") && argc == 3) {
        char target[PATH_MAX];
        ssize_t length = readlink(argv[2], target, sizeof target - 1);
        if (length < 0) return report("readlink", argv[2], -1);
        target[length] = 0;
        printf("readlink %s -> %s\n", argv[2], target);
        return 0;
    }
    if (!strcmp(verb, "create") && argc == 3) {
        int fd = open(argv[2], O_WRONLY | O_CREAT | O_TRUNC, 0644);
        if (fd >= 0) { write(fd, "written\n", 8); close(fd); }
        return report("create", argv[2], fd);
    }
    if (!strcmp(verb, "write") && argc == 3) {
        int fd = open(argv[2], O_WRONLY | O_TRUNC);
        if (fd >= 0) { write(fd, "changed\n", 8); close(fd); }
        return report("write", argv[2], fd);
    }
    if (!strcmp(verb, "mkdir") && argc == 3) return report("mkdir", argv[2], mkdir(argv[2], 0755));
    if (!strcmp(verb, "chmod") && argc == 3) return report("chmod", argv[2], chmod(argv[2], 0777));
    if (!strcmp(verb, "unlink") && argc == 3) return report("unlink", argv[2], unlink(argv[2]));
    if (!strcmp(verb, "rename") && argc == 4) return report("rename", argv[2], rename(argv[2], argv[3]));
    if (!strcmp(verb, "link") && argc == 4) return report("link", argv[2], link(argv[2], argv[3]));
    if (!strcmp(verb, "relink") && argc == 4) {
        unlink(argv[3]);
        return report("relink", argv[3], symlink(argv[2], argv[3]));
    }
    if (!strcmp(verb, "fdwrite") && argc == 3) {
        int pinned = open(argv[2], O_PATH | O_NOFOLLOW);
        if (pinned < 0) return report("fdwrite-pin", argv[2], -1);
        char path[64];
        snprintf(path, sizeof path, "/proc/self/fd/%d", pinned);
        int fd = open(path, O_WRONLY | O_TRUNC);
        if (fd >= 0) { write(fd, "changed\n", 8); close(fd); }
        report("fdwrite", argv[2], fd);
        report("fdchmod", argv[2], chmod(path, 0777));
        return 0;
    }
    if (!strcmp(verb, "remount") && argc == 3)
        return report("remount", argv[2], mount(NULL, argv[2], NULL, MS_REMOUNT | MS_BIND, NULL));
    if (!strcmp(verb, "umount") && argc == 3)
        return report("umount", argv[2], umount2(argv[2], MNT_DETACH));
    if (!strcmp(verb, "ioctl") && argc >= 3) {
        int fd = open("/workspace/ioctl-target", O_RDWR | O_CREAT, 0644);
        if (fd < 0) return report("ioctl-open", "/workspace/ioctl-target", -1);
        for (int i = 2; i < argc; i++) {
            unsigned char buffer[512];
            memset(buffer, 0, sizeof buffer);
            unsigned long request = strtoul(argv[i], NULL, 16);
            report("ioctl", argv[i], ioctl(fd, request, buffer));
        }
        return 0;
    }
    if (!strcmp(verb, "status")) {
        FILE *status = fopen("/proc/self/status", "r");
        if (!status) return 3;
        char line[512];
        while (fgets(line, sizeof line, status))
            if (!strncmp(line, "NoNewPrivs", 10) || !strncmp(line, "Seccomp:", 8)
                || !strncmp(line, "CapEff", 6) || !strncmp(line, "CapPrm", 6))
                fputs(line, stdout);
        return 0;
    }
    if (!strcmp(verb, "fds")) { descriptors("self"); descriptors("1"); return 0; }
    if (!strcmp(verb, "sleep") && argc == 3) { sleep((unsigned)atoi(argv[2])); return 0; }
    return 2;
}
"#;

/// The requests the seccomp program refuses (ADR 0039 and ADR 0050), as `seccomp.rs` lists them.
const REFUSED_IOCTLS: [&str; 4] = ["5423", "c028660f", "c0c0586d", "4018f514"];
/// `TCGETS`: allowed, and answered `ENOTTY` on a regular file, the control for the refusals.
const ALLOWED_IOCTL: &str = "5401";

/// A driver opened on the delegated cgroup with an image store, beside its scratch.
struct Lane {
    /// Owns every path below; kept until the case ends.
    directory: tempfile::TempDir,
    driver: Arc<HostDriver>,
    store: ImageStore,
    store_path: PathBuf,
    workspaces: PathBuf,
    program: Vec<u8>,
}

fn bubblewrap_runs() -> Result<PathBuf, String> {
    let bubblewrap = PathBuf::from("/usr/bin/bwrap");
    if !bubblewrap.is_file() {
        return Err("no bubblewrap at /usr/bin/bwrap".to_owned());
    }
    let ran = std::process::Command::new(&bubblewrap)
        .env_clear()
        .args(crate::process::USER_NAMESPACE_ARGV)
        .args(["--unshare-net", "--ro-bind", "/usr", "/usr"])
        .args([
            "--ro-bind-try",
            "/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
        ])
        .args(["--ro-bind-try", "/bin", "/bin", "--", "/usr/bin/true"])
        .output()
        .map_err(|error| format!("bubblewrap does not start: {error}"))?;
    if ran.status.success() {
        Ok(bubblewrap)
    } else {
        Err(format!(
            "bubblewrap opens no sandbox here: {}",
            String::from_utf8_lossy(&ran.stderr).trim()
        ))
    }
}

/// `PROGRAM` built with the host's `cc` as a static program, or the reason it is not.
fn program(directory: &Path) -> Result<Vec<u8>, String> {
    let source = directory.join("review-program.c");
    let built = directory.join("review-program");
    std::fs::write(&source, PROGRAM).expect("the source");
    let output = std::process::Command::new("cc")
        .args(["-static", "-O1", "-o"])
        .arg(&built)
        .arg(&source)
        .output()
        .map_err(|error| format!("no C compiler named cc: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cc built no static program: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let bytes = std::fs::read(&built).expect("the program");
    if substrate_exec_gate::elf_linkage(&bytes) != substrate_exec_gate::Linkage::Static {
        return Err("cc -static built a program with a PT_INTERP".to_owned());
    }
    Ok(bytes)
}

/// The capsule's program: `PROGRAM`'s `cat` and `create` verbs with the same lines, written
/// against the kernel alone. A static program of glibc is about 770 KB, over a capsule file
/// (`MAX_EXECUTION_CAPSULE_FILE_BYTES`, 256 KiB), so this one links no C library and makes its
/// system calls itself, on `x86_64` and `aarch64`.
const SMALL_PROGRAM: &str = r#"
#if defined(__x86_64__)
__asm__(".text\n.global _start\n_start:\n xor %rbp, %rbp\n mov %rsp, %rdi\n"
        " and $-16, %rsp\n call begin\n hlt\n");
enum { OPENAT = 257, READ = 0, WRITE = 1, CLOSE = 3, EXIT = 231 };
static long call(long n, long a, long b, long c, long d) {
    register long r10 __asm__("r10") = d;
    long r;
    __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10)
                     : "rcx", "r11", "memory");
    return r;
}
#elif defined(__aarch64__)
__asm__(".text\n.global _start\n_start:\n mov x29, #0\n mov x30, #0\n mov x0, sp\n bl begin\n");
enum { OPENAT = 56, READ = 63, WRITE = 64, CLOSE = 57, EXIT = 94 };
static long call(long n, long a, long b, long c, long d) {
    register long x8 __asm__("x8") = n;
    register long x0 __asm__("x0") = a;
    register long x1 __asm__("x1") = b;
    register long x2 __asm__("x2") = c;
    register long x3 __asm__("x3") = d;
    __asm__ volatile("svc 0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2), "r"(x3) : "memory");
    return x0;
}
#else
#error "no system call stub for this machine"
#endif

static long length(const char *text) { long n = 0; while (text[n]) n++; return n; }
static int same(const char *a, const char *b) {
    while (*a && *a == *b) { a++; b++; }
    return *a == *b;
}
static void put(const char *text) { call(WRITE, 1, (long)text, length(text), 0); }
static void number(long value) {
    char digits[24];
    int at = sizeof digits;
    unsigned long rest = value < 0 ? (unsigned long)-value : (unsigned long)value;
    digits[--at] = 0;
    do { digits[--at] = (char)('0' + rest % 10); rest /= 10; } while (rest);
    if (value < 0) digits[--at] = '-';
    put(digits + at);
}
static __attribute__((noreturn)) void leave(long status) {
    for (;;) call(EXIT, status, 0, 0, 0);
}

__attribute__((noreturn, used)) void begin(long *stack) {
    long argc = stack[0];
    char **argv = (char **)(stack + 1);
    if (argc == 3 && same(argv[1], "cat")) {
        long fd = call(OPENAT, -100, (long)argv[2], 0, 0);
        if (fd < 0) { put("open errno="); number(-fd); put("\n"); leave(3); }
        char buffer[4096];
        long n;
        while ((n = call(READ, fd, (long)buffer, sizeof buffer, 0)) > 0)
            call(WRITE, 1, (long)buffer, n, 0);
        leave(0);
    }
    if (argc == 3 && same(argv[1], "create")) {
        long fd = call(OPENAT, -100, (long)argv[2], 01 | 0100 | 01000, 0644);
        if (fd >= 0) { call(WRITE, fd, (long)"written\n", 8, 0); call(CLOSE, fd, 0, 0, 0); }
        put("create "); put(argv[2]);
        put(" rc="); number(fd < 0 ? -1 : 0);
        put(" errno="); number(fd < 0 ? -fd : 0);
        put("\n");
        leave(0);
    }
    leave(2);
}
"#;

/// `SMALL_PROGRAM` built with the host's `cc` as a stripped static program without a C library,
/// small enough for a capsule (`MAX_EXECUTION_CAPSULE_FILE_BYTES`), or the reason it is not.
fn small_program(directory: &Path) -> Result<Vec<u8>, String> {
    let source = directory.join("review-small.c");
    let built = directory.join("review-small");
    std::fs::write(&source, SMALL_PROGRAM).expect("the source");
    let output = std::process::Command::new("cc")
        .args([
            "-static",
            "-no-pie",
            "-nostdlib",
            "-ffreestanding",
            "-fno-builtin",
            "-fno-stack-protector",
            "-Os",
            "-s",
            "-o",
        ])
        .arg(&built)
        .arg(&source)
        .output()
        .map_err(|error| format!("no C compiler named cc: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cc built no static program without a C library: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let bytes = std::fs::read(&built).expect("the program");
    if substrate_exec_gate::elf_linkage(&bytes) != substrate_exec_gate::Linkage::Static {
        return Err("cc -static -nostdlib built a program with a PT_INTERP".to_owned());
    }
    if bytes.len() as u64 > substrate_wire::MAX_EXECUTION_CAPSULE_FILE_BYTES {
        return Err(format!(
            "the program is {} bytes, over a capsule file",
            bytes.len()
        ));
    }
    Ok(bytes)
}

fn open_lane() -> Result<Lane, String> {
    let cgroup = PathBuf::from(
        std::env::var_os("SUBSTRATE_VECTORS_CGROUP_ROOT")
            .ok_or("SUBSTRATE_VECTORS_CGROUP_ROOT is unset")?,
    );
    std::fs::write(cgroup.join("cgroup.subtree_control"), "+cpu +memory +pids")
        .map_err(|_| "the delegated cgroup root does not accept controllers")?;
    bubblewrap_runs()?;
    let directory = tempfile::tempdir().expect("a scratch root");
    let program = program(directory.path())?;
    let store_path = directory.path().join("images");
    std::fs::create_dir(&store_path).expect("a store directory");
    std::fs::set_permissions(&store_path, std::fs::Permissions::from_mode(0o700))
        .expect("owner-private");
    let workspaces = directory.path().join("workspaces");
    let mut config = HostConfig::minimum(&workspaces);
    config.cgroup_root = Some(cgroup);
    config.image_store = Some(store_path.clone());
    let driver = HostDriver::open(config).expect("the driver opens");
    if driver.machine().facts.exec_namespaces.is_none() {
        return Err("the driver proved no confinement floor here".to_owned());
    }
    let store = driver
        .images()
        .ok_or("the open did not prove the image view")?
        .clone();
    for name in ["ws_test", "ws_other"] {
        std::fs::create_dir(workspaces.join(name)).expect("a workspace");
    }
    std::fs::write(workspaces.join("ws_other/secret"), "another run's file\n")
        .expect("another workspace's file");
    Ok(Lane {
        directory,
        driver,
        store,
        store_path,
        workspaces,
        program,
    })
}

fn exec_input(snapshot: &str, argv: &[&str]) -> ExecStartInput {
    ExecStartInput {
        image: None,
        writable_roots: Vec::new(),
        read_only_roots: Vec::new(),
        read_only_files: Vec::new(),
        secret_slots: Vec::new(),
        workspace: "ws_test".to_owned(),
        argv: argv.iter().map(|part| (*part).to_owned()).collect(),
        env: ExecEnvironment {
            allow: vec![],
            set: BTreeMap::new(),
        },
        sandbox: substrate_wire::ConfinementRequest {
            requires: None,
            capability_snapshot: snapshot.to_owned(),
            network: NetworkMode::None,
            aperture: None,
            apertures: Vec::new(),
            profile: SandboxProfile::Workspace,
            required: true,
            exec_subpaths: None,
            exec_denied_paths: Vec::new(),
            local_endpoint_key: None,
        },
        limits: ExecLimits {
            timeout_ms: 20_000,
            output_bytes: 262_144,
            processes: 16,
            memory_bytes: 134_217_728,
            cpu_millis: 10_000,
        },
        wait: true,
        workspace_access: substrate_wire::WorkspaceAccess::ReadWrite,
        scratch: None,
        measurements: BTreeSet::new(),
        capsule: None,
        lease_ttl_ms: Some(60_000),
        workdir: None,
    }
}

impl Lane {
    fn input(&self, argv: &[&str]) -> ExecStartInput {
        exec_input(&self.driver.machine().snapshot, argv)
    }

    /// Publishes `archive` and answers its digest.
    fn publish(&self, archive: &[u8]) -> String {
        let image = digest(archive);
        self.store.create(&image, archive).expect("published");
        image
    }

    fn tree(&self, image: &str) -> PathBuf {
        self.store_path
            .join("trees")
            .join(image.trim_start_matches("sha256:"))
    }

    /// The waited run of `input` on `image`, its standard output as text.
    async fn run_input(&self, id: &str, image: &str, input: &ExecStartInput) -> String {
        match self
            .driver
            .start_exec_on_image(id, "ws_test", &[], input, image)
            .await
        {
            DispatchOutcome::Observed(observed) => {
                assert_eq!(
                    observed.resource.state,
                    ExecState::Exited,
                    "{id}: {:?} {}",
                    observed.resource,
                    String::from_utf8_lossy(&observed.stderr)
                );
                String::from_utf8_lossy(&observed.stdout).into_owned()
            }
            DispatchOutcome::NotDispatched(error)
            | DispatchOutcome::ContainedAbsent(error)
            | DispatchOutcome::OutcomeUnknown(error) => {
                panic!("{id}: the run on the image was not observed: {error:?}")
            }
        }
    }

    async fn run(&self, id: &str, image: &str, argv: &[&str]) -> String {
        self.run_input(id, image, &self.input(argv)).await
    }

    /// The refusal of `input` on `image`, which must not be dispatched.
    async fn refused(&self, id: &str, image: &str, input: &ExecStartInput) -> DriverError {
        match self
            .driver
            .start_exec_on_image(id, "ws_test", &[], input, image)
            .await
        {
            DispatchOutcome::NotDispatched(error) => error,
            DispatchOutcome::Observed(observed) => {
                panic!("{id}: dispatched: {:?}", observed.resource)
            }
            DispatchOutcome::ContainedAbsent(error) | DispatchOutcome::OutcomeUnknown(error) => {
                panic!("{id}: dispatched: {error:?}")
            }
        }
    }

    /// Removes every tree the case published, so the scratch directory can go.
    fn delete(&self, images: &[&str]) {
        for image in images {
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.store.is_held(image).expect("asked") {
                assert!(Instant::now() < deadline, "{image} is still held");
                std::thread::sleep(Duration::from_millis(50));
            }
            self.store.delete(image).expect("deleted");
        }
    }
}

/// A symbolic link `name` to `target`, with a pax `linkpath` so a target over the ustar header's
/// 100 bytes is stored whole.
fn link(tar: &mut Tar, name: &str, target: &str) {
    tar.pax(&[("linkpath", target.as_bytes())])
        .symlink(name, target);
}

/// `(st_dev, st_ino)` of `path`, without following a final link.
fn identity(path: &Path) -> (u64, u64) {
    let metadata = std::fs::symlink_metadata(path).expect("a host path");
    (metadata.dev(), metadata.ino())
}

/// Every regular file and link beneath `root` with its bytes or target, and every entry's mode.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let metadata = std::fs::symlink_metadata(&path).expect("an entry");
        let content = if metadata.file_type().is_symlink() {
            std::fs::read_link(&path)
                .expect("a link")
                .into_os_string()
                .into_encoded_bytes()
        } else if metadata.is_dir() {
            for entry in std::fs::read_dir(&path).expect("a directory") {
                pending.push(entry.expect("an entry").path());
            }
            Vec::new()
        } else {
            std::fs::read(&path).expect("a file")
        };
        found.insert(
            path.strip_prefix(root).expect("beneath").to_path_buf(),
            (metadata.mode(), content),
        );
    }
    found
}

fn errno_of(line: &str) -> Option<i32> {
    line.rsplit("errno=").next()?.trim().parse().ok()
}

/// **Invariant 1 and 5: the floor holds for a run on an image** where the implementor's case does
/// not ask: every request the seccomp program refuses is answered `EACCES` while an allowed one
/// is not; the run has no-new-privileges, a seccomp filter and no effective capability; every
/// tree mount is read-only and `nosuid`; the only writable mounts are the ones every exec has
/// (`/`, `/tmp`, `/workspace`, `/dev` and `/proc`); `/runtime` is the capsule, read-only, though
/// the tree holds a `runtime` link to a host directory; and the tree's `tmp`, `dev`, `proc` and
/// `workspace` entries decide no fixed mount: the workspace write lands in the start's own
/// workspace and a write to `/tmp` reaches no host directory.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)] // One driver, one image, each floor item beside the next.
async fn an_image_run_holds_the_floor_and_its_fixed_mounts() {
    let lane = match open_lane() {
        Ok(lane) => lane,
        Err(cause) => {
            println!("image view review floor: ABSENT ({cause})");
            return;
        }
    };
    let host_target = lane.directory.path().join("host-target");
    std::fs::create_dir(&host_target).expect("a host directory");
    let host_target_text = host_target.to_str().expect("utf-8");
    let other = lane.workspaces.join("ws_other");
    let other_text = other.to_str().expect("utf-8");
    let mut tar = Tar::default();
    tar.directory("bin", 0o755)
        .file("bin/probe", 0o755, &lane.program)
        .directory("etc", 0o755)
        .file("etc/os-release", 0o644, b"ID=review\n");
    let stored = [
        ("tmp", host_target_text),
        ("dev", host_target_text),
        ("proc", host_target_text),
        ("workspace", other_text),
        ("runtime", host_target_text),
    ];
    for (name, target) in stored {
        link(&mut tar, name, target);
    }
    let image = lane.publish(&tar.gzip());
    for (name, target) in stored {
        assert_eq!(
            std::fs::read_link(lane.tree(&image).join(name)).expect("a stored link"),
            Path::new(target),
            "the archive stored another target"
        );
    }

    let mut refused = Vec::new();
    let answer = lane
        .run(
            "ex_rv_ioctl",
            &image,
            &[
                "/bin/probe",
                "ioctl",
                REFUSED_IOCTLS[0],
                REFUSED_IOCTLS[1],
                REFUSED_IOCTLS[2],
                REFUSED_IOCTLS[3],
                ALLOWED_IOCTL,
            ],
        )
        .await;
    for line in answer.lines() {
        let request = line.split(' ').nth(1).unwrap_or_default();
        if REFUSED_IOCTLS.contains(&request) {
            assert_eq!(errno_of(line), Some(libc::EACCES), "{answer}");
            refused.push(request.to_owned());
        } else if request == ALLOWED_IOCTL {
            assert_eq!(errno_of(line), Some(libc::ENOTTY), "{answer}");
        }
    }
    assert_eq!(refused.len(), REFUSED_IOCTLS.len(), "{answer}");
    println!("image view review seccomp ioctl refusals: executed");

    let status = lane
        .run("ex_rv_status", &image, &["/bin/probe", "status"])
        .await;
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .map(str::trim)
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(field("NoNewPrivs:"), "1", "{status}");
    assert_eq!(field("Seccomp:"), "2", "{status}");
    assert_eq!(field("CapEff:"), "0000000000000000", "{status}");
    println!("image view review no new privileges: executed");

    let mountinfo = lane
        .run(
            "ex_rv_mounts",
            &image,
            &["/bin/probe", "cat", "/proc/self/mountinfo"],
        )
        .await;
    let mut tree_mounts = BTreeSet::new();
    for line in mountinfo.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let (point, options) = (fields[4], fields[5]);
        let writable = options.split(',').any(|option| option == "rw");
        if ["/bin", "/etc"].contains(&point) {
            println!("image view review tree mount: {line}");
            tree_mounts.insert(point);
            assert!(!writable, "a tree mount is writable: {line}");
            assert!(
                options.split(',').any(|option| option == "nosuid"),
                "a tree mount is not nosuid: {line}"
            );
        }
        if writable {
            assert!(
                ["/", "/tmp", "/workspace"].contains(&point)
                    || point == "/dev"
                    || point.starts_with("/dev/")
                    || point == "/proc"
                    || point.starts_with("/proc/"),
                "a writable mount no exec has: {line}"
            );
        }
    }
    assert_eq!(tree_mounts.len(), 2, "{mountinfo}");
    println!("image view review read-only nosuid tree and writable set: executed");

    let written = lane
        .run(
            "ex_rv_fixed",
            &image,
            &["/bin/probe", "create", "/workspace/landed"],
        )
        .await;
    assert!(written.contains("rc=0"), "{written}");
    assert!(lane.workspaces.join("ws_test/landed").is_file());
    assert!(
        !other.join("landed").exists(),
        "the tree's workspace link chose the bind"
    );
    let tmp = lane
        .run(
            "ex_rv_tmp",
            &image,
            &["/bin/probe", "create", "/tmp/landed"],
        )
        .await;
    assert!(tmp.contains("rc=0"), "{tmp}");
    assert!(
        std::fs::read_dir(&host_target)
            .expect("listed")
            .next()
            .is_none(),
        "a write in the run reached the host directory a tree link names"
    );
    let null = lane
        .run(
            "ex_rv_dev",
            &image,
            &["/bin/probe", "stat", "/dev/null", "/proc/self/status"],
        )
        .await;
    assert_eq!(null.matches("rc=0").count(), 2, "{null}");
    println!("image view review tree entries decide no fixed mount: executed");

    let capsule_file =
        |path: &str, executable: bool, bytes: &[u8]| substrate_wire::ExecutionCapsuleFile {
            path: path.to_owned(),
            role: substrate_wire::ExecutionCapsuleFileRole::Runtime,
            executable,
            sha256: {
                use sha2::Digest as _;
                hex::encode(sha2::Sha256::digest(bytes))
            },
            content: substrate_wire::Base64Content {
                encoding: substrate_wire::Base64Encoding::Base64,
                data: {
                    use base64::Engine as _;
                    base64::engine::general_purpose::STANDARD.encode(bytes)
                },
            },
        };
    let small = match small_program(lane.directory.path()) {
        Ok(small) => small,
        Err(cause) => {
            println!("image view review read-only runtime over a tree link: ABSENT ({cause})");
            lane.delete(&[&image]);
            return;
        }
    };
    let files = vec![
        capsule_file("marker", false, b"capsule content\n"),
        capsule_file("probe", true, &small),
    ];
    let manifest_sha256 =
        substrate_wire::canonical_execution_capsule_hash("probe", &files).expect("a manifest");
    let mut input = lane.input(&["/runtime/probe", "cat", "/runtime/marker"]);
    input.capsule = Some(substrate_wire::ExecutionCapsuleInput {
        manifest_sha256,
        entrypoint: "probe".to_owned(),
        files,
    });
    let read = lane.run_input("ex_rv_capsule", &image, &input).await;
    assert_eq!(read, "capsule content\n");
    input.argv = ["/runtime/probe", "create", "/runtime/new"]
        .map(str::to_owned)
        .to_vec();
    let write = lane.run_input("ex_rv_capsule_ro", &image, &input).await;
    assert!(write.contains("rc=-1"), "{write}");
    assert!(
        std::fs::read_dir(&host_target)
            .expect("listed")
            .next()
            .is_none(),
        "the capsule write reached the host directory the tree's runtime link names"
    );
    println!("image view review read-only runtime over a tree link: executed");
    lane.delete(&[&image]);
}

/// **Invariant 2: nothing of the host is reachable from a run on an image**, through links the
/// tree stores (absolute and relative, top-level and nested, through `/proc/self/root` and
/// `/proc/1/root`) or directly: the store, its staging and trash, another image's tree, the
/// workspace root and another run's workspace, and `/home`, all of which exist on the host, are
/// absent in the run.
#[tokio::test(flavor = "multi_thread")]
async fn no_host_path_is_reachable_from_an_image_run() {
    let lane = match open_lane() {
        Ok(lane) => lane,
        Err(cause) => {
            println!("image view review host paths: ABSENT ({cause})");
            return;
        }
    };
    let other_archive = Tar::default()
        .directory("data", 0o755)
        .file("data/other", 0o644, b"another image\n")
        .gzip();
    let other_image = lane.publish(&other_archive);
    let text = |path: &Path| path.to_str().expect("utf-8").to_owned();
    let targets = [
        text(&lane.store_path),
        text(&lane.store_path.join("staging")),
        text(&lane.store_path.join("trash")),
        text(&lane.tree(&other_image).join("data/other")),
        text(&lane.workspaces),
        text(&lane.workspaces.join("ws_other/secret")),
        "/home".to_owned(),
    ];
    for target in &targets {
        assert!(Path::new(target).exists(), "{target} exists on the host");
    }
    let deep = "../".repeat(24);
    let mut tar = Tar::default();
    tar.directory("bin", 0o755)
        .file("bin/probe", 0o755, &lane.program)
        .directory("etc", 0o755);
    let mut links = Vec::new();
    let mut stored_links = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        let forms = [
            target.clone(),
            format!("/proc/self/root{target}"),
            format!("/proc/1/root{target}"),
            format!("{deep}{}", target.trim_start_matches('/')),
        ];
        for (form, stored) in forms.iter().enumerate() {
            let top = format!("t{index}f{form}");
            link(&mut tar, &top, stored);
            links.push(format!("/{top}"));
            stored_links.push((top, stored.clone()));
            let nested = format!("etc/n{index}f{form}");
            link(&mut tar, &nested, stored);
            links.push(format!("/{nested}"));
            stored_links.push((nested, stored.clone()));
        }
        links.push(target.clone());
        links.push(format!("/proc/self/root{target}"));
        links.push(format!("/proc/1/root{target}"));
    }
    // Controls: links that resolve inside the run's own root, through the same forms.
    link(&mut tar, "control-top", "/proc/1/root/etc/../bin/probe");
    link(&mut tar, "etc/control-nested", &format!("{deep}bin/probe"));
    let image = lane.publish(&tar.gzip());
    for (name, target) in &stored_links {
        assert_eq!(
            std::fs::read_link(lane.tree(&image).join(name)).expect("a stored link"),
            Path::new(target),
            "the archive stored another target"
        );
    }
    let mut argv = vec!["/bin/probe".to_owned(), "stat".to_owned()];
    argv.extend(links.iter().cloned());
    argv.extend(["/control-top".to_owned(), "/etc/control-nested".to_owned()]);
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let answer = lane.run("ex_rv_links", &image, &argv).await;
    assert_eq!(answer.lines().count(), links.len() + 2, "{answer}");
    for line in answer.lines() {
        if line.contains("control-") {
            assert!(line.contains("rc=0"), "a control does not resolve: {line}");
        } else {
            assert!(
                line.contains("rc=-1"),
                "a host path is reachable in the run: {line}"
            );
        }
    }
    println!("image view review no host path through links: executed");
    lane.delete(&[&image, &other_image]);
}

/// **Invariant 3: a run cannot change the tree, and what it changes in its own view no other
/// run of the digest sees**: creating, writing, chmod, unlink and rename in the tree, a write
/// and a chmod through `/proc/self/fd` of the tree's file, a hard link of the tree's file into
/// the writable workspace, and a remount or unmount of a tree mount are all refused; a top-level
/// link the run replaces on its own root is the stored link again in the next run; and the
/// tree's bytes and modes on the host are what they were.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_changes_nothing_of_the_tree() {
    let lane = match open_lane() {
        Ok(lane) => lane,
        Err(cause) => {
            println!("image view review tree integrity: ABSENT ({cause})");
            return;
        }
    };
    let archive = Tar::default()
        .directory("bin", 0o755)
        .file("bin/probe", 0o755, &lane.program)
        .directory("etc", 0o755)
        .file("etc/os-release", 0o644, b"ID=review\n")
        .directory("odd name\\134x", 0o755)
        .file("odd name\\134x/f", 0o644, b"odd\n")
        .symlink("sbin", "bin")
        .gzip();
    let image = lane.publish(&archive);
    let before = snapshot(&lane.tree(&image));
    let attempts: [&[&str]; 14] = [
        &["create", "/etc/new"],
        &["write", "/etc/os-release"],
        &["chmod", "/etc/os-release"],
        &["unlink", "/etc/os-release"],
        &["rename", "/etc/os-release", "/etc/moved"],
        &["mkdir", "/bin/dir"],
        &["create", "/sbin/through-the-link"],
        &["create", "/odd name\\134x/new"],
        &["fdwrite", "/etc/os-release"],
        &["link", "/etc/os-release", "/workspace/hard"],
        &["remount", "/etc"],
        &["remount", "/bin"],
        &["umount", "/etc"],
        &["chmod", "/etc"],
    ];
    for (index, attempt) in attempts.iter().enumerate() {
        let mut argv = vec!["/bin/probe"];
        argv.extend_from_slice(attempt);
        let answer = lane.run(&format!("ex_rv_rw{index}"), &image, &argv).await;
        for line in answer.lines() {
            assert!(
                line.contains("rc=-1"),
                "the tree changed: {attempt:?}: {line}"
            );
        }
        assert!(!answer.is_empty(), "{attempt:?}");
    }
    assert!(!lane.workspaces.join("ws_test/hard").exists());
    let relinked = lane
        .run(
            "ex_rv_relink",
            &image,
            &["/bin/probe", "relink", "/etc", "/sbin"],
        )
        .await;
    assert!(relinked.contains("rc=0"), "{relinked}");
    let again = lane
        .run("ex_rv_after", &image, &["/bin/probe", "readlink", "/sbin"])
        .await;
    assert_eq!(again, "readlink /sbin -> bin\n");
    let read = lane
        .run(
            "ex_rv_read",
            &image,
            &["/bin/probe", "cat", "/etc/os-release"],
        )
        .await;
    assert_eq!(read, "ID=review\n");
    assert_eq!(
        snapshot(&lane.tree(&image)),
        before,
        "the tree changed on the host"
    );
    println!("image view review tree unchanged by a run: executed");
    lane.delete(&[&image]);
}

/// **Invariant 4: no descriptor of the store or the tree reaches the run, a replaced entry binds
/// the pinned one, and the hold lasts as long as any run of the digest.** Every descriptor the
/// program and bubblewrap's init in the run hold names none of the store's directories, the
/// tree's root, a top-level entry of the tree, the workspace root or another workspace. A view
/// pinned before its entry and its root are swapped on the host binds what was pinned. Of two
/// runs of one digest, the first to end leaves the tree held, and the second releases it.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)] // Descriptors, the swap and the hold of one lane.
async fn no_descriptor_leaks_and_the_bind_and_hold_follow_the_pin() {
    let lane = match open_lane() {
        Ok(lane) => lane,
        Err(cause) => {
            println!("image view review descriptors: ABSENT ({cause})");
            return;
        }
    };
    let archive = Tar::default()
        .directory("bin", 0o755)
        .file("bin/probe", 0o755, &lane.program)
        .directory("etc", 0o755)
        .file("etc/os-release", 0o644, b"ID=review\n")
        .file("top-file", 0o644, b"top\n")
        .gzip();
    let image = lane.publish(&archive);
    let tree = lane.tree(&image);
    let mut forbidden = BTreeMap::new();
    for path in [
        lane.store_path.clone(),
        lane.store_path.join("trees"),
        lane.store_path.join("staging"),
        lane.store_path.join("trash"),
        tree.clone(),
        tree.join("bin"),
        tree.join("etc"),
        tree.join("top-file"),
        lane.workspaces.clone(),
        lane.workspaces.join("ws_other"),
    ] {
        forbidden.insert(identity(&path), path);
    }
    let answer = lane.run("ex_rv_fds", &image, &["/bin/probe", "fds"]).await;
    print!("{answer}");
    let mut seen = 0;
    for line in answer.lines().filter(|line| line.starts_with("fd ")) {
        let field = |name: &str| {
            line.split(' ')
                .find_map(|part| part.strip_prefix(name))
                .and_then(|value| value.parse::<u64>().ok())
        };
        if let (Some(dev), Some(ino)) = (field("dev="), field("ino=")) {
            seen += 1;
            assert!(
                !forbidden.contains_key(&(dev, ino)),
                "a descriptor of {} reaches the run: {line}",
                forbidden[&(dev, ino)].display()
            );
        }
    }
    assert!(seen >= 3, "the program listed no descriptor: {answer}");
    println!("image view review no descriptor of the store in the run: executed");

    let swapped = lane.directory.path().join("swapped");
    std::fs::create_dir_all(swapped.join("tree/etc")).expect("a tree");
    std::fs::create_dir_all(swapped.join("tree/bin")).expect("a tree");
    std::fs::write(swapped.join("tree/etc/marker"), "pinned\n").expect("a file");
    std::fs::write(swapped.join("tree/bin/probe"), &lane.program).expect("the program");
    std::fs::set_permissions(
        swapped.join("tree/bin/probe"),
        std::fs::Permissions::from_mode(0o555),
    )
    .expect("executable");
    let root: std::os::fd::OwnedFd = std::fs::File::open(swapped.join("tree"))
        .expect("the root")
        .into();
    let view = ImageView::pin(root.as_fd(), shadowed_names(false, false)).expect("pinned");
    std::fs::rename(swapped.join("tree/etc"), swapped.join("tree/etc.moved")).expect("moved");
    std::fs::create_dir(swapped.join("tree/etc")).expect("a replacement");
    std::fs::write(swapped.join("tree/etc/marker"), "replaced\n").expect("a file");
    std::fs::rename(swapped.join("tree"), swapped.join("tree.moved")).expect("moved");
    std::fs::create_dir_all(swapped.join("tree/etc")).expect("a replacement root");
    std::fs::write(swapped.join("tree/etc/marker"), "replaced root\n").expect("a file");
    let descriptors = view.raw_fds();
    let mut command = std::process::Command::new("/usr/bin/bwrap");
    command
        .env_clear()
        .args(crate::process::USER_NAMESPACE_ARGV)
        .args([
            "--unshare-pid",
            "--unshare-net",
            "--die-with-parent",
            "--clearenv",
        ])
        .args(view.args())
        .args(["--proc", "/proc", "--dev", "/dev", "--"])
        .args(["/bin/probe", "cat", "/etc/marker"]);
    // SAFETY: `pre_exec` runs after the fork and calls only async-signal-safe `fcntl`.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, move || {
            crate::process::inherit(&descriptors)
        });
    }
    let output = command.output().expect("the sandbox");
    drop(view);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "pinned\n",
        "{output:?}"
    );
    println!("image view review a swapped entry binds the pinned one: executed");

    let start = |id: &'static str, seconds: &'static str| {
        let mut input = lane.input(&["/bin/probe", "sleep", seconds]);
        input.wait = false;
        let driver = Arc::clone(&lane.driver);
        let image = image.clone();
        async move {
            match driver
                .start_exec_on_image(id, "ws_test", &[], &input, &image)
                .await
            {
                DispatchOutcome::Observed(observed) => {
                    assert_eq!(observed.resource.state, ExecState::Running, "{id}");
                }
                _ => panic!("{id} was not started"),
            }
        }
    };
    start("ex_rv_hold_short", "1").await;
    start("ex_rv_hold_long", "4").await;
    let ended = |id: &'static str| {
        let driver = Arc::clone(&lane.driver);
        async move {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let observed = driver.observe_exec(id).await.expect("observed");
                if observed.resource.state != ExecState::Running {
                    assert_eq!(observed.resource.state, ExecState::Exited, "{id}");
                    return;
                }
                assert!(Instant::now() < deadline, "{id} did not end");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    ended("ex_rv_hold_short").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        lane.store.is_held(&image).expect("asked"),
        "the tree was released while a run of it still runs"
    );
    assert_eq!(
        lane.store.delete(&image).expect_err("held").code(),
        "image.in-use"
    );
    ended("ex_rv_hold_long").await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while lane.store.is_held(&image).expect("asked") {
        assert!(
            Instant::now() < deadline,
            "the tree is held after both runs ended"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    println!("image view review the hold lasts while any run of the digest runs: executed");
    lane.delete(&[&image]);
}

/// **Invariant 6: each refusal of a start on an image names no host path, in the stated order.**
/// The digest's form before the store's fact, then a list, `PWD` and a terminal; after the
/// mounts are pinned, `image.not-found` before `image.view-entries-exceeded` before
/// `image.mount-target-absent`; and no message or address carries the scratch root, the store,
/// the workspace root or the host file a start declares.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)] // Every refusal of the list, in its order.
async fn image_refusals_name_no_host_path_in_their_order() {
    let lane = match open_lane() {
        Ok(lane) => lane,
        Err(cause) => {
            println!("image view review refusals: ABSENT ({cause})");
            return;
        }
    };
    let scratch = lane.directory.path().to_str().expect("utf-8").to_owned();
    let host_file = lane.directory.path().join("declared-file");
    std::fs::write(&host_file, "declared\n").expect("a host file");
    let host_file_text = host_file.to_str().expect("utf-8").to_owned();
    let clean = |error: &DriverError, code: &str| {
        assert_eq!(error.code, code, "{error:?}");
        for text in [Some(error.message.as_str()), error.address.as_deref()]
            .into_iter()
            .flatten()
        {
            assert!(
                !text.contains(&scratch) && !text.contains(&host_file_text),
                "a refusal names a host path: {error:?}"
            );
        }
    };
    let archive = Tar::default()
        .directory("bin", 0o755)
        .file("bin/probe", 0o755, &lane.program)
        .directory("etc", 0o755)
        .gzip();
    let image = lane.publish(&archive);
    let mut wide = Tar::default();
    for index in 0..=MAX_IMAGE_VIEW_ENTRIES {
        wide.directory(&format!("d{index}"), 0o755);
    }
    wide.directory("etc", 0o755);
    let wide = lane.publish(&wide.gzip());
    let unknown = format!("sha256:{}", "e".repeat(64));

    let mut everything = lane.input(&["/bin/probe", "sleep", "0"]);
    everything.sandbox.exec_subpaths = Some(vec!["/bin".to_owned()]);
    everything
        .env
        .set
        .insert("PWD".to_owned(), "/workspace".to_owned());
    clean(
        &lane.refused("ex_rv_r1", "sha256:E", &everything).await,
        IMAGE_DIGEST_INVALID,
    );
    clean(
        &lane.refused("ex_rv_r2", &image, &everything).await,
        IMAGE_EXEC_LISTS_UNSERVED,
    );
    everything.sandbox.exec_subpaths = None;
    clean(
        &lane.refused("ex_rv_r3", &image, &everything).await,
        IMAGE_ENV_PWD_UNSERVED,
    );
    let unserved = HostDriver::open(HostConfig::minimum(lane.directory.path().join("unserved")))
        .expect("a driver without a store");
    std::fs::create_dir_all(lane.directory.path().join("unserved/ws_test")).expect("a workspace");
    let plain = lane.input(&["/bin/probe", "sleep", "0"]);
    match unserved
        .start_exec_on_image("ex_rv_r4", "ws_test", &[], &plain, &image)
        .await
    {
        DispatchOutcome::NotDispatched(error) => clean(&error, IMAGE_ARCHIVE_UNSERVED),
        _ => panic!("a driver without a store dispatched a start on an image"),
    }

    if lane.driver.machine().facts.exec_read_only_files.is_none() {
        println!("image view review refusals after pinning: ABSENT (no exec.read-only-files)");
    } else {
        let mut beneath = lane.input(&["/bin/probe", "sleep", "0"]);
        beneath.read_only_files = vec![substrate_wire::ReadOnlyFile {
            host_path: host_file_text.clone(),
            mount: "/etc/declared".to_owned(),
        }];
        clean(
            &lane.refused("ex_rv_r5", &unknown, &beneath).await,
            IMAGE_NOT_FOUND,
        );
        clean(
            &lane.refused("ex_rv_r6", &wide, &beneath).await,
            IMAGE_VIEW_ENTRIES_EXCEEDED,
        );
        let error = lane.refused("ex_rv_r7", &image, &beneath).await;
        clean(&error, IMAGE_MOUNT_TARGET_ABSENT);
        assert_eq!(
            error.address.as_deref(),
            Some("read_only_files"),
            "{error:?}"
        );
        assert!(error.message.contains("/etc/declared"), "{error:?}");
    }

    let mut session = lane.input(&["/bin/probe", "sleep", "0"]);
    session.wait = false;
    let pty = substrate_wire::PipeSessionStartInput {
        capture: substrate_wire::CaptureMode::Recorded,
        exec: session,
        input_limit_bytes: 65_536,
        frame_limit_bytes: 4_096,
        queued_frames: 4,
        mode: substrate_wire::SessionMode::Pty,
        window: Some(substrate_wire::PtyWindow {
            columns: 80,
            rows: 24,
        }),
    };
    match lane
        .driver
        .start_pipe_session_on_image("ex_rv_r8", "ws_test", &[], &pty, &image)
        .await
    {
        DispatchOutcome::NotDispatched(error) => {
            clean(&error, substrate_wire::SESSION_PTY_UNSERVED);
        }
        _ => panic!("a pty session on an image was dispatched"),
    }
    println!("image view review refusals name no host path in their order: executed");
    lane.delete(&[&image, &wide]);
}
