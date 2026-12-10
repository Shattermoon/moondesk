//! Exercise recovery paths that exceed PATH_MAX even though user paths are valid.
use super::*;
use std::ffi::{CString, OsStr};
use std::io::Read as _;
use std::os::fd::{AsRawFd as _, FromRawFd as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;

struct LongMoveFixture {
    root: PathBuf,
    parent: PathBuf,
    destination: PathBuf,
}

impl LongMoveFixture {
    fn new(parent_spare: usize) -> Self {
        let root =
            std::env::temp_dir().join(format!("moondesk-long-move-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let parent_length = usize::try_from(libc::PATH_MAX).unwrap() - parent_spare;
        let mut parent = root.clone();
        while parent.as_os_str().as_bytes().len() < parent_length {
            let remaining = parent_length - parent.as_os_str().as_bytes().len();
            assert!(remaining >= 2);
            // Avoid leaving a one-byte remainder, which cannot hold "/name".
            let component_length = if remaining == 202 {
                199
            } else {
                (remaining - 1).min(200)
            };
            parent.push("p".repeat(component_length));
            fs::create_dir(&parent).unwrap();
        }
        let destination = parent.join("d");
        assert!(destination.as_os_str().as_bytes().len() < libc::PATH_MAX as usize);
        Self {
            root,
            parent,
            destination,
        }
    }

    fn source(&self) -> PathBuf {
        self.root.join("source")
    }

    fn recovery_entries(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.parent)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .as_bytes()
                    .starts_with(b".moondesk-move-")
            })
            .collect()
    }
}

impl Drop for LongMoveFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

// Independent descriptor reads verify retained data without using move_fs.
fn open_child(parent: &fs::File, name: &OsStr, directory: bool) -> fs::File {
    let name = CString::new(name.as_bytes()).unwrap();
    let flags = libc::O_RDONLY
        | libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | if directory { libc::O_DIRECTORY } else { 0 };
    // SAFETY: parent owns a live descriptor, and name is NUL-terminated.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    assert!(
        fd >= 0,
        "openat failed: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: successful openat returned an owned descriptor.
    unsafe { fs::File::from_raw_fd(fd) }
}

fn read_child(parent: &fs::File, name: &str) -> Vec<u8> {
    let mut file = open_child(parent, OsStr::new(name), false);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    bytes
}

fn remove_child(parent: &fs::File, name: &OsStr, directory: bool) {
    let name = CString::new(name.as_bytes()).unwrap();
    let flags = if directory { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: parent owns a live descriptor, and name is NUL-terminated.
    let result = unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) };
    assert_eq!(
        result,
        0,
        "unlinkat failed: {}",
        std::io::Error::last_os_error()
    );
}

#[test]
fn long_path_native_overwrite_preserves_file_and_directory_support() {
    // With 56 bytes spare, the recovery directory fits but /previous does not.
    // With 3 bytes spare, even creating the recovery directory needs a dirfd.
    for (spare, directory) in [(56, false), (3, false), (56, true), (20, true)] {
        let fixture = LongMoveFixture::new(spare);
        let source = fixture.source();
        let outside = fixture.root.join("outside");
        if directory {
            fs::create_dir(&source).unwrap();
            fs::write(source.join("new"), b"complete source").unwrap();
            fs::create_dir(&fixture.destination).unwrap();
            fs::write(fixture.destination.join("old"), b"previous destination").unwrap();
            fs::create_dir(&outside).unwrap();
            fs::write(outside.join("sentinel"), b"outside contents").unwrap();
            std::os::unix::fs::symlink(&outside, fixture.destination.join("link")).unwrap();
        } else {
            fs::write(&source, b"complete source").unwrap();
            fs::write(&fixture.destination, b"previous destination").unwrap();
        }

        move_path(
            &fixture.root.to_string_lossy(),
            &source.to_string_lossy(),
            &fixture.destination.to_string_lossy(),
            true,
            false,
        )
        .unwrap();

        assert!(!source.exists());
        let published = if directory {
            assert!(!fixture.destination.join("old").exists());
            fixture.destination.join("new")
        } else {
            fixture.destination.clone()
        };
        assert_eq!(fs::read(published).unwrap(), b"complete source");
        assert!(fixture.recovery_entries().is_empty());
        if directory {
            assert_eq!(
                fs::read(outside.join("sentinel")).unwrap(),
                b"outside contents",
                "backup cleanup must not traverse a directory symlink"
            );
        }
    }
}

#[test]
fn long_path_cross_device_copy_preserves_files_directories_permissions_and_links() {
    for directory in [false, true] {
        let fixture = LongMoveFixture::new(56);
        let source = fixture.source();
        let outside = fixture.root.join("outside");
        fs::write(&outside, b"outside contents").unwrap();
        let source_data = if directory {
            fs::create_dir_all(source.join("nested")).unwrap();
            std::os::unix::fs::symlink(&outside, source.join("nested/link")).unwrap();
            fs::create_dir(&fixture.destination).unwrap();
            fs::write(fixture.destination.join("old"), b"previous destination").unwrap();
            source.join("nested/data")
        } else {
            fs::write(&fixture.destination, b"previous destination").unwrap();
            source.clone()
        };
        fs::write(&source_data, b"complete source").unwrap();
        fs::set_permissions(&source_data, fs::Permissions::from_mode(0o640)).unwrap();
        let mut rename_calls = 0;
        let mut copy_calls = 0;

        move_path_with_operations(
            &fixture.root.to_string_lossy(),
            &source.to_string_lossy(),
            &fixture.destination.to_string_lossy(),
            true,
            false,
            |from, to| {
                rename_calls += 1;
                if from == source {
                    Err(std::io::Error::from(std::io::ErrorKind::CrossesDevices))
                } else {
                    move_fs::rename(from, to)
                }
            },
            |from, to| {
                copy_calls += 1;
                copy_move_entry(from, to)
            },
        )
        .unwrap();

        assert_eq!(rename_calls, 2);
        assert_eq!(copy_calls, 1);
        assert!(!source.exists());
        let published = if directory {
            assert!(!fixture.destination.join("old").exists());
            assert_eq!(
                fs::read_link(fixture.destination.join("nested/link")).unwrap(),
                outside
            );
            fixture.destination.join("nested/data")
        } else {
            fixture.destination.clone()
        };
        assert_eq!(fs::read(&published).unwrap(), b"complete source");
        assert_eq!(
            fs::metadata(&published).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(fs::read(&outside).unwrap(), b"outside contents");
        assert!(fixture.recovery_entries().is_empty());
    }
}

#[test]
fn long_path_failed_publication_restores_destination_and_removes_partial_recovery() {
    let fixture = LongMoveFixture::new(3);
    let source = fixture.source();
    fs::write(&source, b"complete source").unwrap();
    fs::write(&fixture.destination, b"previous destination").unwrap();
    let mut rename_calls = 0;
    let mut copy_calls = 0;

    let error = move_path_with_operations(
        &fixture.root.to_string_lossy(),
        &source.to_string_lossy(),
        &fixture.destination.to_string_lossy(),
        true,
        false,
        |from, _to| {
            rename_calls += 1;
            if from == source {
                Err(std::io::Error::from(std::io::ErrorKind::CrossesDevices))
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected publication failure",
                ))
            }
        },
        |from, to| {
            copy_calls += 1;
            copy_move_entry(from, to)
        },
    )
    .unwrap_err();

    assert!(error.contains("injected publication failure"));
    assert_eq!(rename_calls, 2);
    assert_eq!(copy_calls, 1);
    assert_eq!(fs::read(&source).unwrap(), b"complete source");
    assert_eq!(
        fs::read(&fixture.destination).unwrap(),
        b"previous destination"
    );
    assert!(fixture.recovery_entries().is_empty());
}

#[test]
fn long_path_failed_publication_keeps_occupied_destination_and_complete_recovery() {
    let fixture = LongMoveFixture::new(56);
    let source = fixture.source();
    fs::write(&source, b"complete source").unwrap();
    fs::write(&fixture.destination, b"previous destination").unwrap();
    let mut rename_calls = 0;
    let mut copy_calls = 0;

    let error = move_path_with_operations(
        &fixture.root.to_string_lossy(),
        &source.to_string_lossy(),
        &fixture.destination.to_string_lossy(),
        true,
        false,
        |from, to| {
            rename_calls += 1;
            if from == source {
                Err(std::io::Error::from(std::io::ErrorKind::CrossesDevices))
            } else {
                fs::write(to, b"concurrent destination")?;
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected occupied publication failure",
                ))
            }
        },
        |from, to| {
            copy_calls += 1;
            copy_move_entry(from, to)
        },
    )
    .unwrap_err();

    assert!(error.contains("Recovery retained at"));
    assert_eq!(rename_calls, 2);
    assert_eq!(copy_calls, 1);
    assert_eq!(fs::read(&source).unwrap(), b"complete source");
    assert_eq!(
        fs::read(&fixture.destination).unwrap(),
        b"concurrent destination"
    );
    let recovery = fixture.recovery_entries();
    assert_eq!(recovery.len(), 1);
    let parent = fs::File::open(&fixture.parent).unwrap();
    let recovery_name = recovery[0].file_name().unwrap();
    let recovery_dir = open_child(&parent, recovery_name, true);
    assert_eq!(
        read_child(&recovery_dir, "previous"),
        b"previous destination"
    );
    assert_eq!(read_child(&recovery_dir, "entry"), b"complete source");

    // Remove only the independently verified fixture entries, using relative names.
    remove_child(&recovery_dir, OsStr::new("previous"), false);
    remove_child(&recovery_dir, OsStr::new("entry"), false);
    drop(recovery_dir);
    remove_child(&parent, recovery_name, true);
    assert!(fixture.recovery_entries().is_empty());
}
