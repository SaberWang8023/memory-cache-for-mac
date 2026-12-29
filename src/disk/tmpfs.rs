use super::{DiskKind, DiskPhase, Mount, MountCheck, State, open_dir};
use crate::{
    config::Disk,
    system::{App, RunAs, exists},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, Metadata, Permissions},
    os::unix::fs::{MetadataExt, PermissionsExt, fchown},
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

impl App {
    pub(super) fn tmpfs_identity(&self, path: &str) -> Result<String> {
        ensure!(
            self.mounted(path)? == Some(Mount::Tmpfs),
            "Could not verify the tmpfs mount at {path}"
        );
        fingerprint(&fs::symlink_metadata(path)?)
    }

    fn clear_tmpfs_intent(&self, path: &str) -> Result<()> {
        // 命令报错时挂载可能已经生效，只有确认路径未挂载才能删除记录。
        self.check_mount(DiskKind::Tmpfs, path)?;
        ensure!(
            self.mounted(path)?.is_none(),
            "Kept the unverified tmpfs record because {path} is mounted"
        );
        self.remove(RunAs::Current, &self.state_path(DiskKind::Tmpfs))
    }

    pub(super) fn create_tmpfs(&self, disk: &Disk, boot: &str) -> Result<State> {
        let relative = DiskKind::Tmpfs.relative_mount(&self.home, &disk.path)?;
        self.timed("tmpfs mount point", || {
            if !exists(&disk.path)? {
                self.prepare_directories(&self.home, &[relative.to_owned()], false)?;
            }
            self.check_mount(DiskKind::Tmpfs, &disk.path)?;
            self.available(&disk.path)
        })?;
        let mut state = State {
            boot: boot.into(),
            path: disk.path.clone(),
            device: String::new(),
            mib: disk.mib,
            phase: DiskPhase::UnverifiedTmpfs,
        };
        // 挂载前记录意图。首次查询失败时不能把后续观察到的挂载直接认作自己的盘。
        self.record(DiskKind::Tmpfs, &state)?;
        if let Err(error) = self.timed("mount_tmpfs", || {
            self.run(
                RunAs::Current,
                "/sbin/mount_tmpfs",
                &["-i", "-s", &format!("{}m", disk.mib), &disk.path],
            )
        }) {
            if let Err(other) = self.clear_tmpfs_intent(&disk.path) {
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
                .and_then(|_| self.clear_tmpfs_intent(&state.path));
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
