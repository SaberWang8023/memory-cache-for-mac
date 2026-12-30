use super::{DiskKind, DiskPhase, Mount, MountCheck, State, open_dir};
use crate::{
    config::Disk,
    i18n::tr,
    system::{App, RunAs, exists, protected_file},
};
use anyhow::{Context, Result, bail, ensure};
use rustix::{
    fs::{AtFlags, CWD, Mode, OFlags, mkdirat, openat, unlinkat},
    io::Errno,
};
use std::{
    ffi::{CString, OsStr},
    fs::{self, File, Metadata, Permissions},
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::{MetadataExt, PermissionsExt, fchown},
    },
    path::Path,
    time::UNIX_EPOCH,
};

fn fingerprint(metadata: &Metadata) -> Result<String> {
    ensure!(metadata.is_dir(), "The mount point is not a directory");
    Ok(format!(
        "{}:{}:{}",
        metadata.dev(),
        metadata.ino(),
        metadata.created()?.duration_since(UNIX_EPOCH)?.as_nanos()
    ))
}

fn open_mount_directory(parent: impl AsFd, path: &Path) -> rustix::io::Result<File> {
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW_ANY | OFlags::CLOEXEC;
    let search = OFlags::from_bits_retain(libc::O_SEARCH as u32);
    match openat(parent.as_fd(), path, flags | search, Mode::empty()) {
        Err(Errno::INVAL) => openat(parent, path, flags | OFlags::RDONLY, Mode::empty()),
        result => result,
    }
    .map(File::from)
}

fn move_exclusive(dir: &File, from: &OsStr, dest: &File, to: &OsStr) -> std::io::Result<()> {
    let from = CString::new(from.as_encoded_bytes())?;
    let to = CString::new(to.as_encoded_bytes())?;
    // 名称均以 NUL 结尾，源和目标目录描述符在调用期间保持打开。
    if unsafe {
        libc::renameatx_np(
            dir.as_raw_fd(),
            from.as_ptr(),
            dest.as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_EXCL,
        )
    } == 0
    {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

// 不对公开的挂载点名称直接执行删除。先移入私有临时目录，再核实实际移入的对象。
// 若并发创建了其他对象，恢复时也绝不覆盖它，保留临时目录供人工核实。
fn retire_mount_point(dir: &File, leaf: &OsStr, staging: &File, expected: &str) -> Result<()> {
    let item = OsStr::new("mount");
    move_exclusive(dir, leaf, staging, item)?;
    let removed = (|| -> Result<bool> {
        let current = match open_mount_directory(staging, Path::new(item)) {
            Ok(file) => file,
            Err(Errno::NOTDIR | Errno::LOOP) => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if fingerprint(&current.metadata()?)? != expected {
            return Ok(false);
        }
        match unlinkat(staging, item, AtFlags::REMOVEDIR) {
            Ok(()) => Ok(true),
            Err(Errno::NOTEMPTY | Errno::NOTDIR) => Ok(false),
            Err(error) => Err(error.into()),
        }
    })();
    if !matches!(removed, Ok(true)) {
        move_exclusive(staging, item, dir, leaf)?;
    }
    removed.map(|_| ())
}

pub fn tmpfs_mount_point(path: &str, expected: Option<&str>) -> Result<Option<String>> {
    let path = Path::new(path);
    ensure!(path.is_absolute(), "Expected an absolute mount point");
    let parent = path.parent().context("Invalid parent directory")?;
    let leaf = path.file_name().context("Invalid mount point name")?;
    let dir = open_mount_directory(CWD, parent)?;
    if let Some(expected) = expected {
        let current = match open_mount_directory(&dir, Path::new(leaf)) {
            Ok(dir) => dir.metadata()?,
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if fingerprint(&current)? != expected || fs::read_dir(path)?.next().is_some() {
            return Ok(None);
        }
    }
    let staged = tempfile::Builder::new()
        .prefix(".ramdisk-")
        .disable_cleanup(true)
        .make_in(parent, |path| {
            let name = path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
            mkdirat(&dir, name, Mode::RWXU)?;
            Ok(())
        })?;
    let staged_leaf = staged
        .path()
        .file_name()
        .context("Invalid staging directory")?;
    let result = (|| -> Result<Option<String>> {
        let staging = open_mount_directory(&dir, Path::new(staged_leaf))?;
        if let Some(expected) = expected {
            retire_mount_point(&dir, leaf, &staging, expected)
                .with_context(|| format!("Check {}", staged.path().display()))?;
            return Ok(None);
        }
        let identity = fingerprint(&staging.metadata()?)?;
        match move_exclusive(&dir, staged_leaf, &dir, leaf) {
            Ok(()) => Ok(Some(identity)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
            Err(e) => Err(e.into()),
        }
    })();
    if !matches!(result, Ok(Some(_))) {
        // 仅清理临时空目录，避免递归进入并发写入的内容。
        let _ = unlinkat(&dir, staged_leaf, AtFlags::REMOVEDIR);
    }
    result
}

impl App {
    pub(super) fn tmpfs_identity(&self, path: &str) -> Result<String> {
        ensure!(
            self.mounted(path)? == Some(Mount::Tmpfs),
            "Could not verify the tmpfs mount at {path}"
        );
        fingerprint(&fs::symlink_metadata(path)?)
    }

    fn mount_point_helper(&self, args: &[&str]) -> Result<String> {
        let binary = self.binary();
        if !cfg!(test) {
            protected_file(&binary)?;
        }
        self.run(RunAs::InstallationOwner, &binary, args)
    }

    pub(super) fn clean_tmpfs_mount_point(&self, state: &State) {
        let Some(identity) = &state.mount_point_id else {
            return;
        };
        let result = (|| -> Result<()> {
            if self.mounted(&state.path)?.is_none() {
                self.mount_point_helper(&["_mount-point", "clean", &state.path, identity])?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.log(
                crate::config::Level::Warn,
                format_args!(
                    "{} {}: {error:#}",
                    tr("无法清理挂载目录", "Could not remove the mount point"),
                    state.path
                ),
            );
        }
    }

    fn clear_tmpfs_intent(&self, state: &State) -> Result<()> {
        // 命令报错后仍可能已有挂载，确认路径未挂载后才清理意图。
        self.check_mount(DiskKind::Tmpfs, &state.path)?;
        ensure!(
            self.mounted(&state.path)?.is_none(),
            "Kept the unverified tmpfs record because {} is mounted",
            state.path
        );
        self.remove(RunAs::Current, &self.state_path(DiskKind::Tmpfs))?;
        self.clean_tmpfs_mount_point(state);
        Ok(())
    }

    pub(super) fn create_tmpfs(&self, disk: &Disk, boot: &str) -> Result<State> {
        let relative = DiskKind::Tmpfs.relative_mount(&self.home, &disk.path)?;
        let mut state = State::pending(disk, boot, String::new(), DiskPhase::UnverifiedTmpfs);
        let prepared = self.timed("tmpfs mount point", || {
            if !exists(&disk.path)? {
                if let Some((parent, _)) = relative.rsplit_once('/')
                    && !exists(&format!("{}/{parent}", self.home))?
                {
                    self.prepare_directories(&self.home, &[parent.to_owned()], false)?;
                }
                let identity = self.mount_point_helper(&["_mount-point", "create", &disk.path])?;
                state.mount_point_id = (!identity.is_empty()).then_some(identity);
            }
            self.check_mount(DiskKind::Tmpfs, &disk.path)?;
            self.available(&disk.path)
        });
        if let Err(error) = prepared.and_then(|()| self.record(DiskKind::Tmpfs, &state)) {
            self.clean_tmpfs_mount_point(&state);
            return Err(error);
        }

        if let Err(error) = self.timed("mount_tmpfs", || {
            self.run(
                RunAs::Current,
                "/sbin/mount_tmpfs",
                &["-i", "-s", &format!("{}m", disk.mib), &disk.path],
            )
        }) {
            if let Err(other) = self.clear_tmpfs_intent(&state) {
                bail!("{error:#}\nFailed to clear the tmpfs record: {other:#}");
            }
            return Err(error);
        }
        let identity = self
            .identity(DiskKind::Tmpfs, &disk.path, "", MountCheck::Normal)
            .with_context(|| {
                format!(
                    "Skipped unmounting {} because the mount could not be verified",
                    disk.path
                )
            })?;
        state.phase = DiskPhase::Initializing { identity };
        if let Err(error) = self.record(DiskKind::Tmpfs, &state) {
            let cleanup = self
                .verify_identity(DiskKind::Tmpfs, &state, MountCheck::BeforeStop)
                .and_then(|_| self.unmount_tmpfs(&state.path))
                .and_then(|_| self.clear_tmpfs_intent(&state));
            if let Err(other) = cleanup {
                bail!("{error:#}\nFailed to clean up the mount: {other:#}");
            }
            return Err(error);
        }
        Ok(state)
    }

    pub(super) fn initialize_tmpfs(&self, state: &State) -> Result<()> {
        let dir = open_dir(&state.path)?;
        ensure!(
            fingerprint(&dir.metadata()?)? == state.identity()?,
            "The mount has changed"
        );
        dir.set_permissions(Permissions::from_mode(0o700))?;
        fchown(&dir, Some(self.uid), None)?;
        Ok(())
    }

    pub(super) fn unmount_tmpfs(&self, path: &str) -> Result<()> {
        self.run(RunAs::Current, "/sbin/umount", &[path])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_between_inspection_and_retirement_is_restored() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = File::open(root.path())?;
        let staging = tempfile::tempdir_in(root.path())?;
        let leaf = OsStr::new("mount");
        let path = root.path().join(leaf);
        fs::create_dir(&path)?;
        let expected = fingerprint(&fs::metadata(&path)?)?;
        fs::rename(&path, root.path().join("previous"))?;
        fs::create_dir(&path)?;
        let replacement = fingerprint(&fs::metadata(&path)?)?;
        retire_mount_point(&dir, leaf, &File::open(staging.path())?, &expected)?;
        assert_eq!(fingerprint(&fs::metadata(path)?)?, replacement);
        assert_eq!(fs::read_dir(staging.path())?.count(), 0);
        Ok(())
    }
}
