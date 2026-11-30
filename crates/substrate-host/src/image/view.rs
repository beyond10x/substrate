//! The run's view on an unpacked tree (design 38 § 3.5, ADR 0055 decision 7).
//!
//! An image run does not get the host's `/usr`, `/bin`, `/lib`, `/lib64` or `/etc/alternatives`.
//! Each top-level entry of the tree is put at `/<name>` on bubblewrap's own tmpfs root instead:
//! a directory or a regular file is bound read-only with `--ro-bind-fd` on a descriptor pinned at
//! admission, and a symbolic link is made again with `--symlink` and its stored target text,
//! which resolves in the run's own root. Bubblewrap creates every mount point on its tmpfs, which
//! the tree itself, read-only, could not hold.
//!
//! The fixed mounts the driver makes at a top-level name (`/proc`, `/dev`, `/tmp`, `/workspace`,
//! and `/runtime` and `/scratch` when the start asks for them) come after; a tree entry of that
//! name is not put in the view at all, which shadows it as the later mount would, and keeps a
//! link in the tree from deciding where a fixed mount lands.
//!
//! A mount the start asks for beneath a tree entry (an aperture's `/etc/hosts`, a declared root
//! at `/opt/tool`) needs its target in the tree, reached with no symbolic link, of the kind the
//! mount binds: the tree is read-only, so bubblewrap cannot create it, and a link on the way
//! would let the tree choose where the mount lands. Otherwise the start is refused
//! [`IMAGE_MOUNT_TARGET_ABSENT`] naming the path of the run's view.

use std::ffi::{CString, OsStr, OsString};
use std::os::fd::{AsFd as _, AsRawFd as _, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Stdio};

use substrate_guarded::fs::openat2_beneath;

use crate::DriverError;

/// The most top-level entries an image view binds: each is one descriptor bubblewrap inherits.
/// A tree with more is refused [`IMAGE_VIEW_ENTRIES_EXCEEDED`] before anything is dispatched.
pub const MAX_IMAGE_VIEW_ENTRIES: usize = 256;
const _: () = assert!(MAX_IMAGE_VIEW_ENTRIES as u64 == substrate_wire::MAX_IMAGE_VIEW_ENTRIES);

/// The tree's fact is absent, so no start names an image (ADR 0055 decision 8).
pub const IMAGE_ARCHIVE_UNSERVED: &str = substrate_wire::IMAGE_ARCHIVE_UNSERVED;
/// The digest is not `sha256:` and 64 lower-case hex (ADR 0055 decision 8).
pub const IMAGE_DIGEST_INVALID: &str = substrate_wire::IMAGE_DIGEST_INVALID;
/// The store holds no tree of the digest (ADR 0055 decision 8).
pub const IMAGE_NOT_FOUND: &str = substrate_wire::IMAGE_NOT_FOUND;
/// A mount target beneath a tree entry that the tree does not hold (ADR 0055 decision 7).
pub const IMAGE_MOUNT_TARGET_ABSENT: &str = substrate_wire::IMAGE_MOUNT_TARGET_ABSENT;
/// A start on an image whose `env.set` carries `PWD` (ADR 0055 decision 7).
pub const IMAGE_ENV_PWD_UNSERVED: &str = substrate_wire::IMAGE_ENV_PWD_UNSERVED;
/// A start on an image that carries an executable list (ADR 0055 decision 7).
pub const IMAGE_EXEC_LISTS_UNSERVED: &str = substrate_wire::IMAGE_EXEC_LISTS_UNSERVED;
/// A tree with more than [`MAX_IMAGE_VIEW_ENTRIES`] top-level entries.
pub const IMAGE_VIEW_ENTRIES_EXCEEDED: &str = substrate_wire::IMAGE_VIEW_ENTRIES_EXCEEDED;

/// The address every image refusal of a start names.
pub(crate) const ADDRESS: &str = "image";

/// The top-level names the driver always mounts itself in an image run.
const ALWAYS_SHADOWED: [&str; 4] = ["proc", "dev", "tmp", "workspace"];

const PATH_FLAGS: i32 = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// What a mount the start asks for binds at its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetKind {
    Directory,
    File,
}

/// One mount target the start asks for, with the request member that named it.
#[derive(Debug, Clone)]
pub(crate) struct MountTarget<'a> {
    pub(crate) path: &'a str,
    pub(crate) kind: TargetKind,
    pub(crate) address: &'static str,
}

#[derive(Debug)]
enum Entry {
    /// A directory or regular file, bound read-only through its pinned descriptor.
    Bind { name: OsString, descriptor: OwnedFd },
    /// A symbolic link, made again on the tmpfs root with its stored target text.
    Link { name: OsString, target: OsString },
}

/// The top-level entries of a tree, pinned for one run's argv.
#[derive(Debug)]
pub(crate) struct ImageView {
    /// The tree's root, `O_PATH`, for the mount-target checks.
    root: OwnedFd,
    entries: Vec<Entry>,
    /// Every top-level name of the tree, the shadowed ones included, for the mount-target rule.
    names: Vec<OsString>,
    shadowed: Vec<&'static str>,
}

/// The top-level names a start's own fixed mounts take: the four every run has, `/runtime` with
/// a capsule and `/scratch` with scratch.
pub(crate) fn shadowed_names(capsule: bool, scratch: bool) -> Vec<&'static str> {
    let mut names = ALWAYS_SHADOWED.to_vec();
    if capsule {
        names.push(top_level(substrate_wire::EXECUTION_CAPSULE_MOUNT));
    }
    if scratch {
        names.push(top_level(substrate_wire::EXEC_SCRATCH_MOUNT));
    }
    names
}

fn top_level(mount: &'static str) -> &'static str {
    mount
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or_default()
}

impl ImageView {
    /// Pins every top-level entry of the tree at `root` except the `shadowed` names: a directory
    /// or regular file by an `O_PATH` descriptor raised above the secret-slot range, a symbolic
    /// link by its target text.
    ///
    /// # Errors
    ///
    /// [`IMAGE_VIEW_ENTRIES_EXCEEDED`] past [`MAX_IMAGE_VIEW_ENTRIES`]; `image.view-failed` for a
    /// listing, open or read that fails, or an entry of another kind, which the unpack never
    /// creates.
    pub(crate) fn pin(
        root: BorrowedFd<'_>,
        shadowed: Vec<&'static str>,
    ) -> Result<Self, DriverError> {
        let failed = |what: &str, error: std::io::Error| {
            DriverError::failed("image.view-failed", format!("image view: {what}: {error}"))
        };
        let listed =
            super::store::list_names(root, MAX_IMAGE_VIEW_ENTRIES).map_err(
                |error| match error {
                    super::store::Listing::TooMany => DriverError::refused(
                        IMAGE_VIEW_ENTRIES_EXCEEDED,
                        format!(
                            "The image holds more than {MAX_IMAGE_VIEW_ENTRIES} top-level entries, \
                         the most one run's view binds."
                        ),
                        ADDRESS,
                    ),
                    super::store::Listing::Failed(error) => failed("listing the tree", error),
                },
            )?;
        let mut entries = Vec::new();
        let mut names = Vec::new();
        for name in listed {
            let os_name = OsString::from_vec(name.as_bytes().to_vec());
            names.push(os_name.clone());
            if shadowed
                .iter()
                .any(|shadow| shadow.as_bytes() == name.as_bytes())
            {
                continue;
            }
            let descriptor = openat2_beneath(root, &name, PATH_FLAGS, 0)
                .map_err(|error| failed("opening an entry", error))?;
            let stat = nix::sys::stat::fstat(descriptor.as_fd())
                .map_err(|errno| failed("observing an entry", errno.into()))?;
            match stat.st_mode & libc::S_IFMT {
                libc::S_IFDIR | libc::S_IFREG => {
                    let descriptor =
                        crate::process::bubblewrap_descriptor(descriptor, "image entry")?;
                    entries.push(Entry::Bind {
                        name: os_name,
                        descriptor,
                    });
                }
                libc::S_IFLNK => {
                    let target = read_link(descriptor.as_fd())
                        .map_err(|error| failed("reading a link", error))?;
                    entries.push(Entry::Link {
                        name: os_name,
                        target,
                    });
                }
                _ => {
                    return Err(DriverError::failed(
                        "image.view-failed",
                        "image view: the tree holds an entry that is neither a directory, a file \
                         nor a symbolic link",
                    ));
                }
            }
        }
        let root = root
            .try_clone_to_owned()
            .map_err(|error| failed("pinning the root", error))?;
        Ok(Self {
            root,
            entries,
            names,
            shadowed,
        })
    }

    /// The bubblewrap options that put the tree's entries in the view, in the tree's listing
    /// order. They replace the base view's system binds, before the fixed mounts.
    pub(crate) fn args(&self) -> Vec<OsString> {
        let mut args = Vec::with_capacity(self.entries.len() * 3);
        for entry in &self.entries {
            match entry {
                Entry::Bind { name, descriptor } => {
                    args.push("--ro-bind-fd".into());
                    args.push(descriptor.as_raw_fd().to_string().into());
                    args.push(at_root(name));
                }
                Entry::Link { name, target } => {
                    args.push("--symlink".into());
                    args.push(target.clone());
                    args.push(at_root(name));
                }
            }
        }
        args
    }

    /// Every descriptor bubblewrap inherits for this view.
    pub(crate) fn raw_fds(&self) -> Vec<RawFd> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Bind { descriptor, .. } => Some(descriptor.as_raw_fd()),
                Entry::Link { .. } => None,
            })
            .collect()
    }

    /// Refuses the first target that lies at or beneath a tree entry the view holds and is not
    /// in the tree as the kind its mount binds, reached with no symbolic link
    /// ([`IMAGE_MOUNT_TARGET_ABSENT`]). A target whose first component the tree lacks, or that
    /// a fixed mount of the start shadows, needs nothing: bubblewrap creates it on its tmpfs.
    ///
    /// # Errors
    ///
    /// [`IMAGE_MOUNT_TARGET_ABSENT`] naming the target and the request member; `image.view-failed`
    /// for an error other than absence.
    pub(crate) fn require_targets(&self, targets: &[MountTarget<'_>]) -> Result<(), DriverError> {
        for target in targets {
            let relative = target.path.trim_start_matches('/');
            let first = relative.split('/').next().unwrap_or_default();
            if first.is_empty()
                || self.shadowed.contains(&first)
                || !self
                    .names
                    .iter()
                    .any(|name| name.as_bytes() == first.as_bytes())
            {
                continue;
            }
            let absent = || {
                DriverError::refused(
                    IMAGE_MOUNT_TARGET_ABSENT,
                    format!(
                        "The mount target {} lies beneath an entry of the image, which is \
                         read-only, and the image holds no {} there reached without a symbolic \
                         link.",
                        target.path,
                        match target.kind {
                            TargetKind::Directory => "directory",
                            TargetKind::File => "regular file",
                        }
                    ),
                    target.address,
                )
            };
            let Ok(path) = CString::new(relative) else {
                return Err(absent());
            };
            let descriptor = match openat2_beneath(self.root.as_fd(), &path, PATH_FLAGS, 0) {
                Ok(descriptor) => descriptor,
                Err(error)
                    if matches!(
                        error.raw_os_error(),
                        Some(libc::ENOENT | libc::ELOOP | libc::ENOTDIR | libc::EXDEV)
                    ) =>
                {
                    return Err(absent());
                }
                Err(error) => {
                    return Err(DriverError::failed(
                        "image.view-failed",
                        format!("image view: opening a mount target: {error}"),
                    ));
                }
            };
            let stat = nix::sys::stat::fstat(descriptor.as_fd()).map_err(|errno| {
                DriverError::failed(
                    "image.view-failed",
                    format!("image view: observing a mount target: {errno}"),
                )
            })?;
            let kind = stat.st_mode & libc::S_IFMT;
            let fits = match target.kind {
                TargetKind::Directory => kind == libc::S_IFDIR,
                TargetKind::File => kind == libc::S_IFREG,
            };
            if !fits {
                return Err(absent());
            }
        }
        Ok(())
    }
}

fn at_root(name: &OsStr) -> OsString {
    let mut path = OsString::from("/");
    path.push(name);
    path
}

/// The target text of the symbolic link `link`, an `O_PATH` descriptor of it.
fn read_link(link: BorrowedFd<'_>) -> std::io::Result<OsString> {
    let mut buffer = vec![0_u8; super::MAX_IMAGE_LINK_TARGET_BYTES + 1];
    // SAFETY: the buffer is live and its length is passed; an empty path reads the link the
    // descriptor names.
    let read = unsafe {
        libc::readlinkat(
            link.as_raw_fd(),
            c"".as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    let read = usize::try_from(read).map_err(|_| std::io::Error::last_os_error())?;
    if read > super::MAX_IMAGE_LINK_TARGET_BYTES || read == 0 {
        return Err(std::io::Error::other(
            "a link target outside the image's bounds",
        ));
    }
    buffer.truncate(read);
    Ok(OsString::from_vec(buffer))
}

/// What the probe's program writes when the nested bind held.
const PROBE_BOUND: &[u8] = b"image-view-bound\n";
/// What the tree itself holds at the path the probe binds over.
const PROBE_TREE: &[u8] = b"image-view-tree\n";

/// The program the probe runs from its tree: a static ELF executable of 0x92 bytes of code, which
/// needs nothing of the view but itself. It fails with status 4 when it can create `/etc/w`,
/// with status 3 when it cannot read `/etc/hosts`, and otherwise writes the first 64 bytes of
/// `/etc/hosts` to standard output and exits 0. `None` where no such program is written for the
/// host's architecture, which leaves the mechanism unproved.
///
/// The code, as assembled (GNU `as`, Intel syntax) and placed at offset 120 of the image:
///
/// ```text
///   mov edi, -100 ; lea rsi, [rip + wpath] ; mov edx, 0x41 ; mov r10d, 0644
///   mov eax, 257 ; syscall                      # openat(AT_FDCWD, "/etc/w", O_WRONLY|O_CREAT)
///   test rax, rax ; jns fail4
///   mov edi, -100 ; lea rsi, [rip + rpath] ; xor edx, edx ; xor r10d, r10d
///   mov eax, 257 ; syscall                      # openat(AT_FDCWD, "/etc/hosts", O_RDONLY)
///   test rax, rax ; js fail3
///   mov edi, eax ; sub rsp, 64 ; mov rsi, rsp ; mov edx, 64 ; xor eax, eax ; syscall   # read
///   test rax, rax ; jle fail3
///   mov rdx, rax ; mov edi, 1 ; mov rsi, rsp ; mov eax, 1 ; syscall                     # write
///   xor edi, edi ; jmp done
/// fail3: mov edi, 3 ; jmp done
/// fail4: mov edi, 4
/// done:  mov eax, 231 ; syscall                 # exit_group
/// wpath: .asciz "/etc/w"
/// rpath: .asciz "/etc/hosts"
/// ```
pub(crate) fn probe_program() -> Option<Vec<u8>> {
    const CODE: [u8; 146] = [
        0xbf, 0x9c, 0xff, 0xff, 0xff, 0x48, 0x8d, 0x35, 0x74, 0x00, 0x00, 0x00, 0xba, 0x41, 0x00,
        0x00, 0x00, 0x41, 0xba, 0xa4, 0x01, 0x00, 0x00, 0xb8, 0x01, 0x01, 0x00, 0x00, 0x0f, 0x05,
        0x48, 0x85, 0xc0, 0x79, 0x51, 0xbf, 0x9c, 0xff, 0xff, 0xff, 0x48, 0x8d, 0x35, 0x58, 0x00,
        0x00, 0x00, 0x31, 0xd2, 0x45, 0x31, 0xd2, 0xb8, 0x01, 0x01, 0x00, 0x00, 0x0f, 0x05, 0x48,
        0x85, 0xc0, 0x78, 0x2d, 0x89, 0xc7, 0x48, 0x83, 0xec, 0x40, 0x48, 0x89, 0xe6, 0xba, 0x40,
        0x00, 0x00, 0x00, 0x31, 0xc0, 0x0f, 0x05, 0x48, 0x85, 0xc0, 0x7e, 0x16, 0x48, 0x89, 0xc2,
        0xbf, 0x01, 0x00, 0x00, 0x00, 0x48, 0x89, 0xe6, 0xb8, 0x01, 0x00, 0x00, 0x00, 0x0f, 0x05,
        0x31, 0xff, 0xeb, 0x0c, 0xbf, 0x03, 0x00, 0x00, 0x00, 0xeb, 0x05, 0xbf, 0x04, 0x00, 0x00,
        0x00, 0xb8, 0xe7, 0x00, 0x00, 0x00, 0x0f, 0x05, 0x2f, 0x65, 0x74, 0x63, 0x2f, 0x77, 0x00,
        0x2f, 0x65, 0x74, 0x63, 0x2f, 0x68, 0x6f, 0x73, 0x74, 0x73, 0x00,
    ];
    const BASE: u64 = 0x40_0000;
    const HEADERS: u64 = 64 + 56;
    if !cfg!(target_arch = "x86_64") {
        return None;
    }
    let total = HEADERS + CODE.len() as u64;
    let mut image = Vec::with_capacity(usize::try_from(total).ok()?);
    // ELF header: 64-bit, little-endian, version 1, System V, executable, x86-64.
    image.extend_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1, 1, 0]);
    image.extend_from_slice(&[0; 8]);
    image.extend_from_slice(&2_u16.to_le_bytes()); // e_type: ET_EXEC
    image.extend_from_slice(&62_u16.to_le_bytes()); // e_machine: EM_X86_64
    image.extend_from_slice(&1_u32.to_le_bytes()); // e_version
    image.extend_from_slice(&(BASE + HEADERS).to_le_bytes()); // e_entry
    image.extend_from_slice(&64_u64.to_le_bytes()); // e_phoff
    image.extend_from_slice(&0_u64.to_le_bytes()); // e_shoff
    image.extend_from_slice(&0_u32.to_le_bytes()); // e_flags
    image.extend_from_slice(&64_u16.to_le_bytes()); // e_ehsize
    image.extend_from_slice(&56_u16.to_le_bytes()); // e_phentsize
    image.extend_from_slice(&1_u16.to_le_bytes()); // e_phnum
    image.extend_from_slice(&64_u16.to_le_bytes()); // e_shentsize
    image.extend_from_slice(&0_u16.to_le_bytes()); // e_shnum
    image.extend_from_slice(&0_u16.to_le_bytes()); // e_shstrndx
    // One PT_LOAD of the whole file, read and execute.
    image.extend_from_slice(&1_u32.to_le_bytes()); // p_type: PT_LOAD
    image.extend_from_slice(&5_u32.to_le_bytes()); // p_flags: R | X
    image.extend_from_slice(&0_u64.to_le_bytes()); // p_offset
    image.extend_from_slice(&BASE.to_le_bytes()); // p_vaddr
    image.extend_from_slice(&BASE.to_le_bytes()); // p_paddr
    image.extend_from_slice(&total.to_le_bytes()); // p_filesz
    image.extend_from_slice(&total.to_le_bytes()); // p_memsz
    image.extend_from_slice(&0x1000_u64.to_le_bytes()); // p_align
    image.extend_from_slice(&CODE);
    Some(image)
}

/// The probe's tree beneath `tree`: `pdir/probe` (the program, mode 0555), `sbin` a symbolic link
/// to `pdir`, and `etc/hosts` holding [`PROBE_TREE`]. Answers the host file whose bytes the probe
/// binds over `/etc/hosts`.
fn build_probe_tree(directory: &Path, program: &[u8]) -> std::io::Result<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let tree = directory.join("tree");
    std::fs::create_dir_all(tree.join("pdir"))?;
    std::fs::create_dir_all(tree.join("etc"))?;
    std::fs::write(tree.join("pdir/probe"), program)?;
    std::fs::set_permissions(
        tree.join("pdir/probe"),
        std::fs::Permissions::from_mode(0o555),
    )?;
    std::os::unix::fs::symlink("pdir", tree.join("sbin"))?;
    std::fs::write(tree.join("etc/hosts"), PROBE_TREE)?;
    std::fs::set_permissions(
        tree.join("etc/hosts"),
        std::fs::Permissions::from_mode(0o444),
    )?;
    let bound = directory.join("bound-hosts");
    std::fs::write(&bound, PROBE_BOUND)?;
    Ok(tree)
}

/// The argv of the probe's throwaway sandbox around `view`: the floor's namespaces, the view in
/// place of the system binds, the fixed mounts, `bound` over `/etc/hosts` beneath the tree's
/// `/etc` where `bound` names a file, and the tree's program through its top-level link.
pub(super) fn probe_command(bubblewrap: &Path, view: &ImageView, bound: Option<&Path>) -> Command {
    let mut command = Command::new(bubblewrap);
    command
        .env_clear()
        .args(crate::process::USER_NAMESPACE_ARGV)
        .args([
            "--unshare-ipc",
            "--unshare-pid",
            "--unshare-net",
            "--unshare-uts",
            "--new-session",
            "--die-with-parent",
            "--clearenv",
        ])
        .args(view.args())
        .args(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
    if let Some(bound) = bound {
        command
            .arg("--ro-bind")
            .arg(bound)
            .arg(substrate_wire::APERTURE_HOSTS_PATH);
    }
    command
        .args(["--chdir", "/", "--", "/sbin/probe"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Proves the image view in one throwaway sandbox (ADR 0055 decision 8, design 38 § 16 I3): a
/// tree of a directory, a file and a symbolic link built in a temporary directory, each bound
/// by descriptor or made again onto bubblewrap's tmpfs root with no host system path, a host
/// file bound over a file inside the tree's read-only `/etc`, and the tree's own program run
/// through the link. It holds only when the program read the bound file, could not create a
/// file in the tree's `/etc`, and exited 0, and the tree's own file is unchanged.
pub(crate) fn mechanism_is_provable(bubblewrap: &Path) -> bool {
    let Some(program) = probe_program() else {
        tracing::warn!("image view withheld: no probe program for this architecture");
        return false;
    };
    let Ok(directory) = tempfile::tempdir() else {
        return false;
    };
    let Ok(tree) = build_probe_tree(directory.path(), &program) else {
        return false;
    };
    let Ok(root) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tree)
    else {
        return false;
    };
    let root = OwnedFd::from(root);
    let Ok(view) = ImageView::pin(root.as_fd(), shadowed_names(false, false)) else {
        return false;
    };
    let descriptors = view.raw_fds();
    let bound = directory.path().join("bound-hosts");
    let mut command = probe_command(bubblewrap, &view, Some(&bound));
    // SAFETY: `pre_exec` runs after the fork and calls only async-signal-safe `fcntl`; the vector
    // is built before the fork and only read after it.
    unsafe {
        command.pre_exec(move || crate::process::inherit(&descriptors));
    }
    let output = command.output();
    drop(view);
    let held = output.is_ok_and(|output| output.status.success() && output.stdout == PROBE_BOUND);
    held && std::fs::read(tree.join("etc/hosts")).is_ok_and(|after| after == PROBE_TREE)
        && std::fs::symlink_metadata(tree.join("etc/w")).is_err()
}

#[cfg(test)]
pub(crate) fn probe_tree_for_tests(directory: &Path) -> Option<std::path::PathBuf> {
    build_probe_tree(directory, &probe_program()?).ok()
}

#[cfg(test)]
pub(crate) fn probe_command_for_tests(
    bubblewrap: &Path,
    view: &ImageView,
    bound: &Path,
) -> Command {
    probe_command(bubblewrap, view, Some(bound))
}
