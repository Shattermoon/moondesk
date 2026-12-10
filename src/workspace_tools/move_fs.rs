//! Filesystem operations for private move recovery paths. The caller's paths can
//! fit the native path limit even when a recovery name or copied child does not.
//! Keep the ordinary APIs, retrying only ENAMETOOLONG through parent descriptors.

use std::{fs, io, path::Path};

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
))]
pub(super) use unix::{
    copy, create_dir_all, hard_link, is_regular_file, remove_dir, remove_dir_all, remove_file,
    rename, rename_noreplace, symlink,
};

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
)))]
pub(super) use std::fs::{copy, create_dir_all, remove_dir, remove_dir_all, remove_file};

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
)))]
pub(super) fn rename(source: &Path, destination: &Path) -> io::Result<()> {
    fs::rename(source, destination)
}

#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
)))]
pub(super) use std::fs::hard_link;

#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    ))
))]
pub(super) use std::os::unix::fs::symlink;

pub(super) fn create_private_dir(path: &Path) -> io::Result<()> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt as _;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    let result = builder.create(path);
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    ))]
    return unix::on_long_path(result, || unix::mkdir(path, 0o700));
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    )))]
    result
}

#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
)))]
pub(super) fn is_regular_file(path: &Path) -> io::Result<bool> {
    Ok(fs::symlink_metadata(path)?.file_type().is_file())
}

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
))]
mod unix {
    use std::ffi::{CStr, CString, OsStr};
    use std::fs::{self, File};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Component, Path};
    use std::ptr::NonNull;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    const SEARCH_FLAGS: libc::c_int = libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    const SEARCH_FLAGS: libc::c_int = libc::O_SEARCH | libc::O_CLOEXEC;

    pub(super) fn on_long_path<T>(
        result: io::Result<T>,
        retry: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        match result {
            Err(error) if error.raw_os_error() == Some(libc::ENAMETOOLONG) => retry(),
            other => other,
        }
    }

    fn c_path(path: &OsStr) -> io::Result<CString> {
        CString::new(path.as_bytes())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
    }

    fn syscall(result: libc::c_int) -> io::Result<()> {
        if result == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn open_at(
        directory: RawFd,
        name: &CStr,
        flags: libc::c_int,
        mode: libc::mode_t,
    ) -> io::Result<OwnedFd> {
        // SAFETY: name is NUL-terminated, and the descriptor is borrowed for this
        // call. A successful open returns a fresh descriptor owned by this value.
        let fd = unsafe { libc::openat(directory, name.as_ptr(), flags, mode as libc::c_int) };
        if fd == -1 {
            Err(io::Error::last_os_error())
        } else {
            // SAFETY: fd was just returned by openat and has one owner.
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    fn search_directory(path: &Path) -> io::Result<OwnedFd> {
        let name = c_path(path.as_os_str())?;
        on_long_path(open_at(libc::AT_FDCWD, &name, SEARCH_FLAGS, 0), || {
            walk_directory(path, false)
        })
    }

    fn walk_directory(path: &Path, create: bool) -> io::Result<OwnedFd> {
        let base = if path.is_absolute() { c"/" } else { c"." };
        let mut directory = open_at(libc::AT_FDCWD, base, SEARCH_FLAGS, 0)?;
        for component in path.components() {
            let name = match component {
                Component::RootDir | Component::CurDir => continue,
                Component::ParentDir => c"..".to_owned(),
                Component::Normal(name) => c_path(name)?,
                Component::Prefix(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Unexpected path prefix",
                    ));
                }
            };
            directory = match open_at(directory.as_raw_fd(), &name, SEARCH_FLAGS, 0) {
                Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                    // SAFETY: the live parent and NUL-terminated child are valid.
                    let created = syscall(unsafe {
                        libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o777)
                    });
                    match created {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(error),
                    }
                    open_at(directory.as_raw_fd(), &name, SEARCH_FLAGS, 0)?
                }
                other => other?,
            };
        }
        Ok(directory)
    }

    struct Entry {
        parent: OwnedFd,
        name: CString,
    }

    impl Entry {
        fn new(path: &Path) -> io::Result<Self> {
            let name = path.file_name().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "Move entry has no file name")
            })?;
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            Ok(Self {
                parent: search_directory(parent)?,
                name: c_path(name)?,
            })
        }
    }

    pub(super) fn mkdir(path: &Path, mode: libc::mode_t) -> io::Result<()> {
        let entry = Entry::new(path)?;
        // SAFETY: the descriptor and NUL-terminated name remain live.
        syscall(unsafe { libc::mkdirat(entry.parent.as_raw_fd(), entry.name.as_ptr(), mode) })
    }

    pub(crate) fn create_dir_all(path: &Path) -> io::Result<()> {
        // Directory creation is idempotent: any prefix already created by std
        // remains in place. Recursive copies retry each leaf operation separately.
        on_long_path(fs::create_dir_all(path), || {
            walk_directory(path, true).map(|_| ())
        })
    }

    pub(crate) fn rename(source: &Path, destination: &Path) -> io::Result<()> {
        on_long_path(fs::rename(source, destination), || {
            let source = Entry::new(source)?;
            let destination = Entry::new(destination)?;
            // SAFETY: both descriptors and names are live for this call.
            syscall(unsafe {
                libc::renameat(
                    source.parent.as_raw_fd(),
                    source.name.as_ptr(),
                    destination.parent.as_raw_fd(),
                    destination.name.as_ptr(),
                )
            })
        })
    }

    fn exclusive_rename(
        source_parent: RawFd,
        source: &CStr,
        destination_parent: RawFd,
        destination: &CStr,
    ) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        let flags = libc::RENAME_NOREPLACE;
        #[cfg(target_os = "android")]
        let flags = libc::RENAME_NOREPLACE as libc::c_uint;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        // SAFETY: both descriptors and NUL-terminated names are borrowed.
        let result = unsafe {
            libc::renameat2(
                source_parent,
                source.as_ptr(),
                destination_parent,
                destination.as_ptr(),
                flags,
            )
        };
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        // SAFETY: both descriptors and NUL-terminated names are borrowed.
        let result = unsafe {
            libc::renameatx_np(
                source_parent,
                source.as_ptr(),
                destination_parent,
                destination.as_ptr(),
                libc::RENAME_EXCL,
            )
        };
        syscall(result)
    }

    pub(crate) fn rename_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
        let from = c_path(source.as_os_str())?;
        let to = c_path(destination.as_os_str())?;
        on_long_path(
            exclusive_rename(libc::AT_FDCWD, &from, libc::AT_FDCWD, &to),
            || {
                let source = Entry::new(source)?;
                let destination = Entry::new(destination)?;
                exclusive_rename(
                    source.parent.as_raw_fd(),
                    &source.name,
                    destination.parent.as_raw_fd(),
                    &destination.name,
                )
            },
        )
    }

    pub(crate) fn hard_link(source: &Path, destination: &Path) -> io::Result<()> {
        on_long_path(fs::hard_link(source, destination), || {
            let source = Entry::new(source)?;
            let destination = Entry::new(destination)?;
            // SAFETY: both descriptors and NUL-terminated names are live.
            syscall(unsafe {
                libc::linkat(
                    source.parent.as_raw_fd(),
                    source.name.as_ptr(),
                    destination.parent.as_raw_fd(),
                    destination.name.as_ptr(),
                    0,
                )
            })
        })
    }

    fn entry_mode(parent: RawFd, name: &CStr) -> io::Result<libc::mode_t> {
        let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: fstatat initializes metadata on success. No symlink is followed.
        syscall(unsafe {
            libc::fstatat(
                parent,
                name.as_ptr(),
                metadata.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })?;
        // SAFETY: fstatat succeeded and initialized the stat value.
        Ok(unsafe { metadata.assume_init() }.st_mode)
    }

    pub(crate) fn is_regular_file(path: &Path) -> io::Result<bool> {
        on_long_path(
            fs::symlink_metadata(path).map(|metadata| metadata.file_type().is_file()),
            || {
                let entry = Entry::new(path)?;
                Ok(
                    entry_mode(entry.parent.as_raw_fd(), &entry.name)? & libc::S_IFMT
                        == libc::S_IFREG,
                )
            },
        )
    }

    pub(crate) fn symlink(target: &Path, destination: &Path) -> io::Result<()> {
        on_long_path(std::os::unix::fs::symlink(target, destination), || {
            let destination = Entry::new(destination)?;
            let target = c_path(target.as_os_str())?;
            // SAFETY: the link text is copied verbatim, not opened or followed.
            syscall(unsafe {
                libc::symlinkat(
                    target.as_ptr(),
                    destination.parent.as_raw_fd(),
                    destination.name.as_ptr(),
                )
            })
        })
    }

    fn open_file(path: &Path, flags: libc::c_int) -> io::Result<File> {
        let name = c_path(path.as_os_str())?;
        let descriptor = on_long_path(
            open_at(libc::AT_FDCWD, &name, flags | libc::O_CLOEXEC, 0),
            || {
                let entry = Entry::new(path)?;
                open_at(
                    entry.parent.as_raw_fd(),
                    &entry.name,
                    flags | libc::O_CLOEXEC,
                    0,
                )
            },
        )?;
        Ok(File::from(descriptor))
    }

    pub(crate) fn copy(source: &Path, destination: &Path) -> io::Result<u64> {
        on_long_path(fs::copy(source, destination), || {
            let mut reader = open_file(source, libc::O_RDONLY)?;
            let metadata = reader.metadata()?;
            if !metadata.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the source path is neither a regular file nor a symlink to a regular file",
                ));
            }
            let destination = Entry::new(destination)?;
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            {
                // Match std::fs::copy: clone when possible, including metadata,
                // before opening a truncating destination.
                // SAFETY: descriptors and basename are valid for this call.
                let cloned = unsafe {
                    libc::fclonefileat(
                        reader.as_raw_fd(),
                        destination.parent.as_raw_fd(),
                        destination.name.as_ptr(),
                        0,
                    )
                };
                if cloned == 0 {
                    return Ok(metadata.len());
                }
                let error = io::Error::last_os_error();
                if !matches!(
                    error.raw_os_error(),
                    Some(libc::ENOTSUP | libc::EEXIST | libc::EXDEV)
                ) {
                    return Err(error);
                }
            }
            let mode = metadata.permissions().mode();
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            let mode = mode as libc::mode_t;
            let mut writer = File::from(open_at(
                destination.parent.as_raw_fd(),
                &destination.name,
                libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
                mode,
            )?);
            let writer_is_file = writer.metadata()?.is_file();
            if writer_is_file {
                // Set mode before writing, as std does (including read-only and
                // set-id modes, which writing may legitimately alter).
                writer.set_permissions(metadata.permissions())?;
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            return io::copy(&mut reader, &mut writer);
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            copy_apple(&mut reader, &mut writer, writer_is_file)
        })
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    fn copy_apple(reader: &mut File, writer: &mut File, regular: bool) -> io::Result<u64> {
        struct CopyState(libc::copyfile_state_t);
        impl Drop for CopyState {
            fn drop(&mut self) {
                // SAFETY: this state has one owner and was allocated successfully.
                unsafe { libc::copyfile_state_free(self.0) };
            }
        }
        // SAFETY: allocating an independent copyfile state needs no arguments.
        let state = unsafe { libc::copyfile_state_alloc() };
        if state.is_null() {
            return Err(io::Error::last_os_error());
        }
        let state = CopyState(state);
        let flags = if regular {
            libc::COPYFILE_DATA | libc::COPYFILE_METADATA
        } else {
            libc::COPYFILE_DATA
        };
        // SAFETY: both files and the state remain live until the copy completes.
        syscall(unsafe {
            libc::fcopyfile(reader.as_raw_fd(), writer.as_raw_fd(), state.0, flags)
        })?;
        let mut copied: libc::off_t = 0;
        // SAFETY: COPYFILE_STATE_COPIED writes an off_t to the supplied pointer.
        syscall(unsafe {
            libc::copyfile_state_get(
                state.0,
                libc::COPYFILE_STATE_COPIED as u32,
                (&raw mut copied).cast(),
            )
        })?;
        Ok(copied as u64)
    }

    fn unlink(parent: RawFd, name: &CStr, flags: libc::c_int) -> io::Result<()> {
        // SAFETY: the descriptor and name are borrowed for this call.
        syscall(unsafe { libc::unlinkat(parent, name.as_ptr(), flags) })
    }

    pub(crate) fn remove_file(path: &Path) -> io::Result<()> {
        on_long_path(fs::remove_file(path), || {
            let entry = Entry::new(path)?;
            unlink(entry.parent.as_raw_fd(), &entry.name, 0)
        })
    }

    pub(crate) fn remove_dir(path: &Path) -> io::Result<()> {
        on_long_path(fs::remove_dir(path), || {
            let entry = Entry::new(path)?;
            unlink(entry.parent.as_raw_fd(), &entry.name, libc::AT_REMOVEDIR)
        })
    }

    struct DirectoryStream {
        pointer: NonNull<libc::DIR>,
        descriptor: RawFd,
    }

    impl DirectoryStream {
        fn open(parent: RawFd, name: &CStr) -> io::Result<Self> {
            // Enumeration needs a fresh readable description, not an O_PATH
            // handle or a dup sharing another stream's offset. Never follow links.
            let directory = open_at(
                parent,
                name,
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0,
            )?;
            // SAFETY: fdopendir takes ownership only when it succeeds.
            let pointer = NonNull::new(unsafe { libc::fdopendir(directory.as_raw_fd()) })
                .ok_or_else(io::Error::last_os_error)?;
            Ok(Self {
                pointer,
                descriptor: directory.into_raw_fd(),
            })
        }

        fn next_name(&mut self) -> io::Result<Option<CString>> {
            // readdir returns null for both EOF and error; clear errno first.
            // SAFETY: these pointers refer to this thread's errno storage.
            unsafe {
                #[cfg(target_os = "linux")]
                {
                    *libc::__errno_location() = 0;
                }
                #[cfg(target_os = "android")]
                {
                    *libc::__errno() = 0;
                }
                #[cfg(any(target_os = "macos", target_os = "ios"))]
                {
                    *libc::__error() = 0;
                }
            }
            // SAFETY: the stream is live and only accessed through &mut self.
            let entry = unsafe { libc::readdir(self.pointer.as_ptr()) };
            if entry.is_null() {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(0) {
                    return Ok(None);
                }
                return Err(error);
            }
            // SAFETY: readdir supplies a NUL-terminated name, copied before the
            // next call can reuse its storage.
            Ok(Some(
                unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_owned(),
            ))
        }
    }

    impl Drop for DirectoryStream {
        fn drop(&mut self) {
            // SAFETY: this stream owns its descriptor and is closed exactly once.
            unsafe { libc::closedir(self.pointer.as_ptr()) };
        }
    }

    fn remove_tree(parent: RawFd, name: &CStr, root: bool) -> io::Result<()> {
        let mode = entry_mode(parent, name)? & libc::S_IFMT;
        if mode != libc::S_IFDIR {
            if root && mode != libc::S_IFLNK {
                return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
            }
            return unlink(parent, name, 0);
        }
        let mut directory = match DirectoryStream::open(parent, name) {
            Ok(directory) => directory,
            Err(error) if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
                // A directory replaced by a link is unlinked, never traversed.
                return unlink(parent, name, 0);
            }
            Err(error) => return Err(error),
        };
        while let Some(child) = directory.next_name()? {
            if child.as_c_str() == c"." || child.as_c_str() == c".." {
                continue;
            }
            match remove_tree(directory.descriptor, &child, false) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        drop(directory);
        unlink(parent, name, libc::AT_REMOVEDIR)
    }

    pub(crate) fn remove_dir_all(path: &Path) -> io::Result<()> {
        on_long_path(fs::remove_dir_all(path), || {
            // std may already have removed some children. Enumerating what is
            // left resumes cleanup and never retries a previously copied entry.
            let entry = Entry::new(path)?;
            remove_tree(entry.parent.as_raw_fd(), &entry.name, true)
        })
    }
}
