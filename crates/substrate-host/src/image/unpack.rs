//! Creates the entries of a tar beneath a staging directory under the rules of design 38 § 3.3.
//!
//! Every name is created relative to a directory descriptor that was itself opened with
//! [`openat2_beneath`] (beneath, no symbolic link, no magic link, no mount), one component at a
//! time, so no path text is resolved by anything that would follow a link. Regular files are
//! created `O_CREAT | O_EXCL | O_NOFOLLOW`; a symbolic link is `symlinkat` and is never
//! followed; a hard link is `linkat` without `AT_SYMLINK_FOLLOW`, to a regular file the archive
//! already unpacked. A name that exists already is a path named twice.
//!
//! **Memory.** Beside one 64 KiB copy buffer, one pax header of at most
//! [`MAX_IMAGE_PAX_HEADER_BYTES`](super::MAX_IMAGE_PAX_HEADER_BYTES) and the paths of the entry being
//! read, an unpack holds the map of the directories it made, whose modes it sets once every entry
//! is in: at most [`MAX_IMAGE_DIRECTORY_PATH_BYTES`] bytes of paths, 16 MiB, and a fixed overhead
//! for each of at most [`MAX_IMAGE_ENTRIES`](super::MAX_IMAGE_ENTRIES) directories, a few MiB more.
//! An archive whose directories need more paths is `image.archive-limit` naming the bound.
//!
//! **Layers.** An OCI image is the layers of its manifest applied in order into one tree (ADR 0059
//! decision 4), each by [`Unpacker::apply`] under the same rules, the bounds counted for the image
//! as a whole. Within a layer a path is named once; an entry of a layer replaces what the layers
//! below left at its path, and a directory over a directory merges into it. A whiteout
//! `.wh.<name>` removes `<name>` of the layers below, `.wh..wh..opq` empties its directory of
//! them, and neither is stored. A whiteout removes only what the layers below created, so one
//! that follows an entry of its own layer that it would remove is refused by name, as is a
//! whiteout of any other form. A layer also keeps the paths it named and passed through, whose
//! bytes count against [`MAX_IMAGE_DIRECTORY_PATH_BYTES`] for that layer.

use std::collections::{BTreeMap, HashSet};
use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io::{Read, Write as _};
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;

use nix::errno::Errno;
use nix::fcntl::AtFlags;
use nix::sys::stat::{Mode, SFlag};
use substrate_guarded::fs::openat2_beneath;

use super::tar::{Entry, Kind, TarReader};
use super::{
    EntryRefusal, ImageBound, ImageError, ImageLimits, MAX_IMAGE_DIRECTORY_PATH_BYTES,
    MAX_IMAGE_LINK_TARGET_BYTES, MAX_IMAGE_PATH_BYTES, MAX_IMAGE_PATH_COMPONENT_BYTES,
};

const DIRECTORY_FLAGS: i32 =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
const CREATE_FLAGS: i32 =
    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
/// The mode every directory has while the unpack writes into it.
const WORKING_DIRECTORY_MODE: u32 = 0o700;
/// The mode a directory gets that the archive creates only as a parent of an entry.
const IMPLIED_DIRECTORY_MODE: u32 = 0o755;
const COPY_BUFFER_BYTES: usize = 64 * 1024;

/// What one unpack created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unpacked {
    /// Entries created, directories the unpack made for entries beneath them included.
    pub entries: u64,
    /// The bytes of the regular files written.
    pub content_bytes: u64,
    /// The bytes the gzip stream inflated to.
    pub inflated_bytes: u64,
    /// The mode the root entry (`.` or `./`) named, if the archive held one.
    pub root_mode: Option<u32>,
}

/// The finished mode of a regular file: its permission bits and the sticky bit, without
/// `setuid`, `setgid` and every write bit (design 38 § 3.3).
pub(super) fn file_mode(mode: u32) -> u32 {
    mode & 0o1555
}

/// The finished mode of a directory: as a file's, and always readable and searchable by the
/// store's owner, which reads and removes the tree.
pub(super) fn directory_mode(mode: u32) -> u32 {
    (mode & 0o1555) | 0o500
}

#[derive(Debug, Clone, Copy)]
struct Directory {
    /// The layer that named the directory by an entry of its own; `None` while it was only made
    /// for the entries beneath it. An archive is layer 0.
    named_in: Option<u32>,
    mode: u32,
}

/// A path after the leading `./` and trailing `/` are dropped.
enum Normal {
    Root,
    Path(Vec<u8>),
}

/// The name of a whiteout that makes its directory opaque.
const OPAQUE: &[u8] = b".wh..wh..opq";
/// The prefix of a whiteout's name.
const WHITEOUT: &[u8] = b".wh.";

/// One tree being unpacked from an archive, or from the layers of an OCI image in order.
pub(super) struct Unpacker<'a> {
    root: BorrowedFd<'a>,
    limits: ImageLimits,
    entries: u64,
    content_bytes: u64,
    /// The bytes every layer applied so far inflated to.
    inflated_bytes: u64,
    directories: BTreeMap<Vec<u8>, Directory>,
    /// The bytes of every key of `directories`.
    directory_path_bytes: u64,
    root_mode: Option<u32>,
    root_named: bool,
    /// Whether the input is the layers of an OCI image: an entry replaces what a layer below
    /// left, and a whiteout removes it.
    layered: bool,
    /// The layer being applied.
    layer: u32,
    /// Every path the layer being applied named or passed through, for a layered unpack.
    layer_paths: HashSet<Vec<u8>>,
    /// The bytes of every path of `layer_paths`.
    layer_path_bytes: u64,
}

/// Unpacks the tar `archive` beneath `root`, an empty directory the caller made and removes on
/// any error, and gives the stream back after the end of the archive.
pub(super) fn unpack<R: Read>(
    root: BorrowedFd<'_>,
    archive: R,
    limits: ImageLimits,
) -> Result<(Unpacked, R), ImageError> {
    let mut unpacker = Unpacker::new(root, limits, false);
    let archive = unpacker.apply(archive)?;
    Ok((unpacker.finish()?, archive))
}

impl<'a> Unpacker<'a> {
    /// An unpack beneath `root`, an empty directory the caller made and removes on any error;
    /// `layered` for the layers of an OCI image.
    pub(super) fn new(root: BorrowedFd<'a>, limits: ImageLimits, layered: bool) -> Self {
        Self {
            root,
            limits,
            entries: 0,
            content_bytes: 0,
            inflated_bytes: 0,
            directories: BTreeMap::new(),
            directory_path_bytes: 0,
            root_mode: None,
            root_named: false,
            layered,
            layer: 0,
            layer_paths: HashSet::new(),
            layer_path_bytes: 0,
        }
    }

    /// Applies the tar `layer` over what the unpack holds and gives the stream back after the
    /// end of the archive. The inflated bytes of every layer count against one bound.
    pub(super) fn apply<R: Read>(&mut self, layer: R) -> Result<R, ImageError> {
        let bound = self.limits.max_unpacked_bytes;
        let image_bound = |error| match error {
            ImageError::ArchiveLimit {
                bound: ImageBound::UnpackedBytes,
                ..
            } => ImageError::ArchiveLimit {
                bound: ImageBound::UnpackedBytes,
                limit: bound,
            },
            error => error,
        };
        let mut reader = TarReader::new(layer, bound.saturating_sub(self.inflated_bytes));
        let mut buffer = vec![0_u8; COPY_BUFFER_BYTES];
        self.root_named = false;
        self.layer_paths.clear();
        self.layer_path_bytes = 0;
        while let Some(entry) = reader.next_entry().map_err(image_bound)? {
            self.create(&entry, &mut reader, &mut buffer)
                .map_err(image_bound)?;
        }
        self.inflated_bytes = self.inflated_bytes.saturating_add(reader.inflated());
        self.layer += 1;
        Ok(reader.into_inner())
    }

    /// Gives every directory its finished mode and answers what the unpack created.
    pub(super) fn finish(self) -> Result<Unpacked, ImageError> {
        self.finish_directories()?;
        Ok(Unpacked {
            entries: self.entries,
            content_bytes: self.content_bytes,
            inflated_bytes: self.inflated_bytes,
            root_mode: self.root_mode,
        })
    }

    fn create<R: Read>(
        &mut self,
        entry: &Entry,
        reader: &mut TarReader<R>,
        buffer: &mut [u8],
    ) -> Result<(), ImageError> {
        self.count_entry()?;
        let refused = |refusal| ImageError::refused(&entry.path, refusal);
        if let Kind::Refused(kind) = entry.kind {
            return Err(refused(EntryRefusal::Kind(kind)));
        }
        let path = match normalize(&entry.path).map_err(refused)? {
            Normal::Root => {
                if entry.kind != Kind::Directory {
                    return Err(refused(EntryRefusal::RootNotDirectory));
                }
                if self.root_named {
                    return Err(refused(EntryRefusal::Duplicate));
                }
                self.root_named = true;
                self.root_mode = Some(entry.mode);
                return Ok(());
            }
            Normal::Path(path) => path,
        };
        let (parent_path, name) = split_last(&path);
        if self.layered && name.starts_with(WHITEOUT) {
            return self.whiteout(entry, &path, parent_path, name);
        }
        let name = CString::new(name).expect("a normalized path holds no NUL");
        let parent = self.open_parent(&entry.path, parent_path)?;
        if self.layered {
            self.replace_below(&parent, &path, &name, entry)?;
        }
        match entry.kind {
            Kind::Regular => self.write_file(&parent, &name, entry, reader, buffer),
            Kind::Directory => self.make_directory(&parent, &path, &name, entry),
            Kind::Symlink => make_symlink(&parent, &name, entry),
            Kind::HardLink => self.make_hard_link(&parent, &name, entry),
            Kind::Refused(_) => unreachable!("refused above"),
        }
    }

    /// Records a directory the unpack made, within [`MAX_IMAGE_DIRECTORY_PATH_BYTES`] of paths.
    fn remember(&mut self, path: Vec<u8>, directory: Directory) -> Result<(), ImageError> {
        self.directory_path_bytes = self.directory_path_bytes.saturating_add(path.len() as u64);
        if self.directory_path_bytes > MAX_IMAGE_DIRECTORY_PATH_BYTES {
            return Err(ImageError::ArchiveLimit {
                bound: ImageBound::DirectoryPathBytes,
                limit: MAX_IMAGE_DIRECTORY_PATH_BYTES,
            });
        }
        self.directories.insert(path, directory);
        Ok(())
    }

    fn count_entry(&mut self) -> Result<(), ImageError> {
        self.entries += 1;
        if self.entries > self.limits.max_entries {
            return Err(ImageError::ArchiveLimit {
                bound: ImageBound::Entries,
                limit: self.limits.max_entries,
            });
        }
        Ok(())
    }

    /// Opens the directory `parent_path` beneath the root one component at a time, creating a
    /// component the archive has not created yet.
    fn open_parent(&mut self, entry: &[u8], parent_path: &[u8]) -> Result<OwnedFd, ImageError> {
        let mut current = openat2_beneath(self.root, c".", DIRECTORY_FLAGS, 0)
            .map_err(|error| ImageError::io("opening the staging root", error))?;
        if parent_path.is_empty() {
            return Ok(current);
        }
        let mut end = 0;
        for component in parent_path.split(|&byte| byte == b'/') {
            end += component.len();
            let name = CString::new(component).expect("a normalized path holds no NUL");
            current = match openat2_beneath(current.as_fd(), &name, DIRECTORY_FLAGS, 0) {
                Ok(next) => next,
                Err(error) => match error.raw_os_error() {
                    Some(libc::ENOENT) => {
                        self.count_entry()?;
                        nix::sys::stat::mkdirat(
                            current.as_fd(),
                            name.as_c_str(),
                            Mode::from_bits_truncate(WORKING_DIRECTORY_MODE),
                        )
                        .map_err(|errno| ImageError::io("creating a directory", errno.into()))?;
                        self.remember(
                            parent_path[..end].to_vec(),
                            Directory {
                                named_in: None,
                                mode: IMPLIED_DIRECTORY_MODE,
                            },
                        )?;
                        openat2_beneath(current.as_fd(), &name, DIRECTORY_FLAGS, 0)
                            .map_err(|error| ImageError::io("opening a directory", error))?
                    }
                    Some(libc::ELOOP) => {
                        return Err(ImageError::refused(entry, EntryRefusal::BeneathSymlink));
                    }
                    // `O_DIRECTORY | O_NOFOLLOW` answers `ENOTDIR` for a symbolic link too.
                    Some(libc::ENOTDIR) => {
                        let link = nix::sys::stat::fstatat(
                            current.as_fd(),
                            name.as_c_str(),
                            AtFlags::AT_SYMLINK_NOFOLLOW,
                        )
                        .is_ok_and(|stat| {
                            SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT
                                == SFlag::S_IFLNK
                        });
                        let refusal = if link {
                            EntryRefusal::BeneathSymlink
                        } else {
                            EntryRefusal::BeneathFile
                        };
                        return Err(ImageError::refused(entry, refusal));
                    }
                    _ => return Err(ImageError::io("opening a directory", error)),
                },
            };
            if self.layered {
                self.mark(&parent_path[..end])?;
            }
            end += 1;
        }
        Ok(current)
    }

    /// Records that the layer being applied named or passed through `path`, within
    /// [`MAX_IMAGE_DIRECTORY_PATH_BYTES`] of paths per layer.
    fn mark(&mut self, path: &[u8]) -> Result<(), ImageError> {
        if self.layer_paths.contains(path) {
            return Ok(());
        }
        self.layer_path_bytes = self.layer_path_bytes.saturating_add(path.len() as u64);
        if self.layer_path_bytes > MAX_IMAGE_DIRECTORY_PATH_BYTES {
            return Err(ImageError::ArchiveLimit {
                bound: ImageBound::DirectoryPathBytes,
                limit: MAX_IMAGE_DIRECTORY_PATH_BYTES,
            });
        }
        self.layer_paths.insert(path.to_vec());
        Ok(())
    }

    /// Before an entry of a layer is created at `path`: a path the layer already named is named
    /// twice; what a layer below left there goes, unless both are directories, which merge.
    fn replace_below(
        &mut self,
        parent: &OwnedFd,
        path: &[u8],
        name: &CStr,
        entry: &Entry,
    ) -> Result<(), ImageError> {
        let merges = entry.kind == Kind::Directory && self.directories.contains_key(path);
        if !merges {
            if self.layer_paths.contains(path) {
                return Err(ImageError::refused(&entry.path, EntryRefusal::Duplicate));
            }
            self.remove_below(parent, path, name)?;
        }
        self.mark(path)
    }

    /// Removes what the layers below left at `path`, the entry `name` of `parent`, with
    /// everything beneath it; nothing where nothing is there.
    fn remove_below(
        &mut self,
        parent: &OwnedFd,
        path: &[u8],
        name: &CStr,
    ) -> Result<(), ImageError> {
        match nix::sys::stat::fstatat(parent.as_fd(), name, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(_) => {}
            Err(Errno::ENOENT) => return Ok(()),
            Err(errno) => return Err(ImageError::io("observing an entry", errno.into())),
        }
        super::store::remove_unsynced(parent.as_fd(), name)?;
        let mut beneath = path.to_vec();
        beneath.push(b'/');
        let mut after = path.to_vec();
        after.push(b'/' + 1);
        let gone: Vec<Vec<u8>> = self
            .directories
            .range(beneath..after)
            .map(|(key, _)| key.clone())
            .chain(self.directories.contains_key(path).then(|| path.to_vec()))
            .collect();
        for key in gone {
            self.directory_path_bytes = self.directory_path_bytes.saturating_sub(key.len() as u64);
            self.directories.remove(&key);
        }
        Ok(())
    }

    /// A whiteout of a layer at `path`, the entry `name` of `parent_path`: `.wh..wh..opq`
    /// removes every entry of its directory the layers below left, `.wh.<name>` the entry
    /// `<name>`. Neither is stored.
    fn whiteout(
        &mut self,
        entry: &Entry,
        path: &[u8],
        parent_path: &[u8],
        name: &[u8],
    ) -> Result<(), ImageError> {
        let refused = |refusal| ImageError::refused(&entry.path, refusal);
        if self.layer_paths.contains(path) {
            return Err(refused(EntryRefusal::Duplicate));
        }
        let parent = self.open_parent(&entry.path, parent_path)?;
        let prefix = |child: &[u8]| {
            let mut path = parent_path.to_vec();
            if !path.is_empty() {
                path.push(b'/');
            }
            path.extend_from_slice(child);
            path
        };
        if name == OPAQUE {
            let children =
                super::store::list_names(parent.as_fd(), usize::MAX).map_err(|listing| {
                    let error = match listing {
                        super::store::Listing::Failed(error) => error,
                        super::store::Listing::TooMany => std::io::Error::other("too many entries"),
                    };
                    ImageError::io("listing a directory", error)
                })?;
            let children: Vec<(Vec<u8>, CString)> = children
                .into_iter()
                .map(|child| (prefix(child.as_bytes()), child))
                .collect();
            if children
                .iter()
                .any(|(child, _)| self.layer_paths.contains(child))
            {
                return Err(refused(EntryRefusal::WhiteoutAfterEntry));
            }
            for (child, child_name) in children {
                self.remove_below(&parent, &child, &child_name)?;
            }
        } else {
            let target = &name[WHITEOUT.len()..];
            if target.is_empty()
                || target.starts_with(WHITEOUT)
                || target == b"."
                || target == b".."
            {
                return Err(refused(EntryRefusal::WhiteoutInvalid));
            }
            let target_path = prefix(target);
            if self.layer_paths.contains(&target_path) {
                return Err(refused(EntryRefusal::WhiteoutAfterEntry));
            }
            let target = CString::new(target).expect("a normalized path holds no NUL");
            self.remove_below(&parent, &target_path, &target)?;
        }
        self.mark(path)
    }

    fn write_file<R: Read>(
        &mut self,
        parent: &OwnedFd,
        name: &CStr,
        entry: &Entry,
        reader: &mut TarReader<R>,
        buffer: &mut [u8],
    ) -> Result<(), ImageError> {
        let file = openat2_beneath(parent.as_fd(), name, CREATE_FLAGS, 0o600).map_err(|error| {
            if error.raw_os_error() == Some(libc::EEXIST) {
                ImageError::refused(&entry.path, EntryRefusal::Duplicate)
            } else {
                ImageError::io("creating a file", error)
            }
        })?;
        let mut file = File::from(file);
        loop {
            let read = reader.read_data(buffer)?;
            if read == 0 {
                break;
            }
            file.write_all(&buffer[..read])
                .map_err(|error| ImageError::io("writing a file", error))?;
            self.content_bytes += read as u64;
        }
        nix::sys::stat::fchmod(&file, Mode::from_bits_truncate(file_mode(entry.mode)))
            .map_err(|errno| ImageError::io("setting a file's mode", errno.into()))
    }

    fn make_directory(
        &mut self,
        parent: &OwnedFd,
        path: &[u8],
        name: &CStr,
        entry: &Entry,
    ) -> Result<(), ImageError> {
        if let Some(directory) = self.directories.get_mut(path) {
            if directory.named_in == Some(self.layer) {
                return Err(ImageError::refused(&entry.path, EntryRefusal::Duplicate));
            }
            directory.named_in = Some(self.layer);
            directory.mode = entry.mode;
            return Ok(());
        }
        nix::sys::stat::mkdirat(
            parent.as_fd(),
            name,
            Mode::from_bits_truncate(WORKING_DIRECTORY_MODE),
        )
        .map_err(|errno| exists_or_io(errno, entry, "creating a directory"))?;
        self.remember(
            path.to_vec(),
            Directory {
                named_in: Some(self.layer),
                mode: entry.mode,
            },
        )?;
        Ok(())
    }

    fn make_hard_link(
        &self,
        parent: &OwnedFd,
        name: &CStr,
        entry: &Entry,
    ) -> Result<(), ImageError> {
        let refused = || ImageError::refused(&entry.path, EntryRefusal::HardLinkTarget);
        let Ok(Normal::Path(target)) = normalize(&entry.link) else {
            return Err(refused());
        };
        let (target_parent, target_name) = split_last(&target);
        let target_parent = if target_parent.is_empty() {
            c".".to_owned()
        } else {
            CString::new(target_parent).expect("a normalized path holds no NUL")
        };
        let directory = openat2_beneath(self.root, &target_parent, DIRECTORY_FLAGS, 0)
            .map_err(|_| refused())?;
        let target_name = OsStr::from_bytes(target_name);
        let stat = nix::sys::stat::fstatat(&directory, target_name, AtFlags::AT_SYMLINK_NOFOLLOW)
            .map_err(|_| refused())?;
        if SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT != SFlag::S_IFREG {
            return Err(refused());
        }
        nix::unistd::linkat(&directory, target_name, parent, name, AtFlags::empty())
            .map_err(|errno| exists_or_io(errno, entry, "creating a hard link"))
    }

    /// Sets each directory's finished mode, deepest first, so a directory still takes its
    /// entries' changes while they are made. The root's mode is the store's to set, after the
    /// tree is published.
    fn finish_directories(&self) -> Result<(), ImageError> {
        let mut directories: Vec<(&Vec<u8>, &Directory)> = self.directories.iter().collect();
        directories.sort_by_key(|(path, _)| std::cmp::Reverse(depth(path)));
        for (path, directory) in directories {
            let path = CString::new(path.as_slice()).expect("a normalized path holds no NUL");
            let opened = openat2_beneath(self.root, &path, DIRECTORY_FLAGS, 0)
                .map_err(|error| ImageError::io("opening a directory", error))?;
            nix::sys::stat::fchmod(
                &opened,
                Mode::from_bits_truncate(directory_mode(directory.mode)),
            )
            .map_err(|errno| ImageError::io("setting a directory's mode", errno.into()))?;
        }
        Ok(())
    }
}

fn make_symlink(parent: &OwnedFd, name: &CStr, entry: &Entry) -> Result<(), ImageError> {
    let refused = |refusal| ImageError::refused(&entry.path, refusal);
    if entry.link.is_empty() {
        return Err(refused(EntryRefusal::LinkTargetEmpty));
    }
    if entry.link.len() > MAX_IMAGE_LINK_TARGET_BYTES {
        return Err(refused(EntryRefusal::LinkTargetTooLong));
    }
    let target = CString::new(entry.link.as_slice()).map_err(|_| refused(EntryRefusal::NulByte))?;
    nix::unistd::symlinkat(target.as_c_str(), parent, name)
        .map_err(|errno| exists_or_io(errno, entry, "creating a symbolic link"))
}

fn exists_or_io(errno: Errno, entry: &Entry, operation: &'static str) -> ImageError {
    if errno == Errno::EEXIST {
        ImageError::refused(&entry.path, EntryRefusal::Duplicate)
    } else {
        ImageError::io(operation, errno.into())
    }
}

fn depth(path: &[u8]) -> usize {
    path.split(|&byte| byte == b'/').count()
}

/// The parent of a normalized path and its last component.
fn split_last(path: &[u8]) -> (&[u8], &[u8]) {
    match path.iter().rposition(|&byte| byte == b'/') {
        Some(at) => (&path[..at], &path[at + 1..]),
        None => (&[], path),
    }
}

/// The path rules of design 38 § 3.3: relative, a leading `./` dropped, no NUL, no `..`, no
/// empty or `.` component, no component over 255 bytes and no path over 4,095 bytes. A trailing
/// `/` is dropped, and `.` alone is the root.
fn normalize(raw: &[u8]) -> Result<Normal, EntryRefusal> {
    if raw.is_empty() {
        return Err(EntryRefusal::EmptyPath);
    }
    if raw.contains(&0) {
        return Err(EntryRefusal::NulByte);
    }
    if raw.len() > MAX_IMAGE_PATH_BYTES {
        return Err(EntryRefusal::PathTooLong);
    }
    if raw[0] == b'/' {
        return Err(EntryRefusal::AbsolutePath);
    }
    let mut path = raw;
    while let Some(rest) = path.strip_prefix(b"./") {
        path = rest;
    }
    while let Some(rest) = path.strip_suffix(b"/") {
        path = rest;
    }
    if path.is_empty() || path == b"." {
        return Ok(Normal::Root);
    }
    for component in path.split(|&byte| byte == b'/') {
        match component {
            b"" => return Err(EntryRefusal::EmptyComponent),
            b"." => return Err(EntryRefusal::CurrentComponent),
            b".." => return Err(EntryRefusal::ParentComponent),
            component if component.len() > MAX_IMAGE_PATH_COMPONENT_BYTES => {
                return Err(EntryRefusal::ComponentTooLong);
            }
            _ => {}
        }
    }
    Ok(Normal::Path(path.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::{EntryRefusal, Normal, directory_mode, file_mode, normalize};

    fn path(raw: &str) -> Result<String, EntryRefusal> {
        normalize(raw.as_bytes()).map(|normal| match normal {
            Normal::Root => ".".to_owned(),
            Normal::Path(path) => String::from_utf8(path).expect("utf-8"),
        })
    }

    #[test]
    fn a_path_is_relative_without_dot_dot_and_loses_a_leading_dot_slash() {
        assert_eq!(path("./etc/os-release"), Ok("etc/os-release".to_owned()));
        assert_eq!(path("././usr/bin/"), Ok("usr/bin".to_owned()));
        assert_eq!(path("./"), Ok(".".to_owned()));
        assert_eq!(path("."), Ok(".".to_owned()));
        assert_eq!(path(""), Err(EntryRefusal::EmptyPath));
        assert_eq!(path("/etc/passwd"), Err(EntryRefusal::AbsolutePath));
        assert_eq!(path("../x"), Err(EntryRefusal::ParentComponent));
        assert_eq!(path("a/../../x"), Err(EntryRefusal::ParentComponent));
        assert_eq!(path("a//b"), Err(EntryRefusal::EmptyComponent));
        assert_eq!(path("a/./b"), Err(EntryRefusal::CurrentComponent));
        assert_eq!(path("a\0b"), Err(EntryRefusal::NulByte));
        assert_eq!(path(&"c".repeat(256)), Err(EntryRefusal::ComponentTooLong));
        assert_eq!(path(&"c".repeat(255)), Ok("c".repeat(255)));
        let long = vec!["d"; 2048].join("/");
        assert_eq!(long.len(), 4095);
        assert!(path(&long).is_ok());
        assert_eq!(path(&format!("{long}x")), Err(EntryRefusal::PathTooLong));
    }

    #[test]
    fn a_mode_loses_setuid_setgid_and_write_bits_and_keeps_the_sticky_bit() {
        assert_eq!(file_mode(0o4755), 0o555);
        assert_eq!(file_mode(0o2711), 0o511);
        assert_eq!(file_mode(0o1777), 0o1555);
        assert_eq!(file_mode(0o644), 0o444);
        assert_eq!(directory_mode(0o1777), 0o1555);
        assert_eq!(directory_mode(0o000), 0o500);
        assert_eq!(directory_mode(0o2755), 0o555);
    }
}
