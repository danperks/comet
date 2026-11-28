//! Copies that cost one filesystem event, not one per file.
//!
//! On a Mac with endpoint security (Cyberhaven, Santa, Kandji ESF) every
//! file a process creates is an event those tools handle, and that handling,
//! not the bytes, is what a copy costs: a 3,000-file tree took 50–100 s with
//! `cp -R` or `cp -c -R` and 0.3 s as one `clonefile(2)` of the directory
//! (`docs/reference/worktree-setup.md`). So anything the engine copies into
//! a worktree goes through here: one copy-on-write clone of the whole tree
//! where the filesystem can, a file-by-file copy where it can't.

use std::io;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Method {
    /// One `clonefile(2)` for the whole tree.
    Cloned,
    /// File by file: no clones on this filesystem, or across volumes.
    Copied,
}

/// `src`, a file or a whole directory tree, appears at `dst` as an APFS
/// copy-on-write clone: one syscall, no extra disk until either side
/// changes. Fails when `dst` exists, across volumes, on a filesystem without
/// clones, and off macOS.
#[cfg(target_os = "macos")]
pub(crate) fn clone(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = |path: &Path| {
        std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::other("path has a NUL byte"))
    };
    let (src, dst) = (c_path(src)?, c_path(dst)?);
    // SAFETY: both are valid NUL-terminated C strings for the call's duration.
    let rc = unsafe { libc::clonefile(src.as_ptr(), dst.as_ptr(), 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn clone(_src: &Path, _dst: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "directory clones need APFS",
    ))
}

/// [`clone`], or a copy file by file where that can't be done. Symbolic
/// links are copied as links, never followed. `dst` must not exist; a copy
/// that fails part-way is removed.
pub(crate) fn clone_or_copy(src: &Path, dst: &Path) -> io::Result<Method> {
    if dst.symlink_metadata().is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", dst.display()),
        ));
    }
    // `clonefile` follows a link it is given; one inside a tree stays a link.
    let is_link = src.symlink_metadata()?.file_type().is_symlink();
    if !is_link && clone(src, dst).is_ok() {
        return Ok(Method::Cloned);
    }
    // A directory clone is not atomic: clear what a failed one left.
    remove(dst);
    match copy_tree(src, dst) {
        Ok(()) => Ok(Method::Copied),
        Err(err) => {
            remove(dst);
            Err(err)
        }
    }
}

/// `std::fs::copy` clones each file where the filesystem can (APFS, and
/// reflinks through `copy_file_range` on Linux), so this still shares disk;
/// it only costs an event per file.
fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        copy_link(src, dst)
    } else if kind.is_dir() {
        std::fs::create_dir(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
        // Last, so a read-only directory can still be filled.
        std::fs::set_permissions(dst, meta.permissions())
    } else if kind.is_file() {
        std::fs::copy(src, dst).map(drop)
    } else {
        // Sockets, pipes, devices: nothing to copy.
        Ok(())
    }
}

#[cfg(unix)]
fn copy_link(src: &Path, dst: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(std::fs::read_link(src)?, dst)
}

#[cfg(not(unix))]
fn copy_link(_src: &Path, _dst: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symbolic links are not copied on this platform",
    ))
}

fn remove(path: &Path) {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(path);
        }
        Err(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tree/{a.txt, sub/b.txt, sub/link -> b.txt}`.
    fn tree(root: &Path) -> std::path::PathBuf {
        let tree = root.join("tree");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::write(tree.join("a.txt"), b"a").unwrap();
        std::fs::write(tree.join("sub/b.txt"), b"b").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("b.txt", tree.join("sub/link")).unwrap();
        tree
    }

    fn assert_same_tree(copy: &Path, original: &Path) {
        assert_eq!(std::fs::read(copy.join("a.txt")).unwrap(), b"a");
        assert_eq!(std::fs::read(copy.join("sub/b.txt")).unwrap(), b"b");
        #[cfg(unix)]
        {
            let link = copy.join("sub/link");
            assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
            assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("b.txt"));
        }
        // A copy, not a link to the original: writes stay private.
        std::fs::write(copy.join("a.txt"), b"changed").unwrap();
        assert_eq!(std::fs::read(original.join("a.txt")).unwrap(), b"a");
    }

    #[test]
    fn clone_tree_copies_a_whole_tree_in_one_clone_where_it_can() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tree(tmp.path());
        let dst = tmp.path().join("copy");

        let method = clone_or_copy(&src, &dst).unwrap();
        // The macOS temp dir is on APFS; elsewhere it is copied file by file.
        if cfg!(target_os = "macos") {
            assert_eq!(method, Method::Cloned);
        } else {
            assert_eq!(method, Method::Copied);
        }
        assert_same_tree(&dst, &src);
    }

    #[test]
    fn clone_tree_falls_back_to_a_copy_file_by_file() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tree(tmp.path());
        let dst = tmp.path().join("copy");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(src.join("a.txt"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }

        copy_tree(&src, &dst).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = dst.join("a.txt").metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        assert_same_tree(&dst, &src);
    }

    #[cfg(unix)]
    #[test]
    fn clone_tree_copies_a_link_as_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret"), b"s").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let dst = tmp.path().join("copy");

        assert_eq!(clone_or_copy(&link, &dst).unwrap(), Method::Copied);
        assert!(dst.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_link(&dst).unwrap(), outside);
    }

    #[test]
    fn clone_tree_never_replaces_what_is_already_there() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tree(tmp.path());
        let dst = tmp.path().join("copy");
        std::fs::create_dir(&dst).unwrap();
        std::fs::write(dst.join("mine"), b"keep").unwrap();

        let err = clone_or_copy(&src, &dst).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(dst.join("mine")).unwrap(), b"keep");
        assert!(!dst.join("a.txt").exists());

        let missing = clone_or_copy(&tmp.path().join("nope"), &tmp.path().join("other"));
        assert_eq!(missing.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(!tmp.path().join("other").exists());
    }
}
