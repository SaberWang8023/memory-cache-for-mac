mod apfs;
mod state;
mod status;
mod tmpfs;

use crate::{
    config::{Disk, Level, relative},
    i18n::tr,
    system::{App, Mount, RunAs, exists},
};
use anyhow::{Context, Result, ensure};
use state::DiskPhase;
pub use state::{LiveDisk, State};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
pub use tmpfs::tmpfs_mount_point;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskKind {
    Tmpfs,
    Apfs,
}

#[derive(Clone, Copy, PartialEq)]
enum MountCheck {
    Normal,
    BeforeStop,
}

impl DiskKind {
    pub const ALL: [Self; 2] = [Self::Tmpfs, Self::Apfs];

    pub fn name(self) -> &'static str {
        match self {
            Self::Tmpfs => "tmpfs",
            Self::Apfs => "apfs",
        }
    }

    pub fn relative_mount<'a>(self, base: &str, path: &'a str) -> Result<&'a str> {
        let rel = path.strip_prefix(&format!("{base}/")).with_context(|| {
            format!(
                "{} {base}",
                tr("挂载点必须位于此目录下", "The mount point must be under")
            )
        })?;
        relative(rel)?;
        ensure!(
            path.len() < 1024
                && (self == Self::Tmpfs || (!rel.contains('/') && !rel.starts_with('-'))),
            "{} {path}",
            tr("挂载路径或卷名无效", "Invalid mount path or volume name:")
        );
        Ok(rel)
    }

    pub fn run_as(self) -> RunAs {
        match self {
            Self::Tmpfs => RunAs::Current,
            Self::Apfs => RunAs::InstallationOwner,
        }
    }
}

fn open_dir(path: &str) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_DIRECTORY)
        .open(path)?)
}

impl State {
    pub fn check_new_mount_path(&self, path: &str) -> Result<()> {
        let path = Path::new(path);
        let mounted = Path::new(&self.path);
        let problem = tr(
            "新挂载点在当前盘内。请选用当前盘以外的路径。",
            "The new mount point is inside the current disk. Choose a path outside the disk.",
        );
        ensure!(!path.starts_with(mounted), problem);
        if !exists(&self.path)? {
            return Ok(());
        }

        // 文件系统可能忽略大小写或规范化 Unicode。用祖先目录的实际身份复核。
        let active = fs::symlink_metadata(mounted)?;
        for ancestor in path.ancestors() {
            match fs::symlink_metadata(ancestor) {
                Ok(metadata) => ensure!(
                    (metadata.dev(), metadata.ino()) != (active.dev(), active.ino()),
                    problem
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

impl App {
    pub fn check_mount(&self, kind: DiskKind, path: &str) -> Result<()> {
        let base = match kind {
            DiskKind::Tmpfs => &self.home,
            DiskKind::Apfs => &self.volumes,
        };
        self.check_dirs(base, kind.relative_mount(base, path)?)
    }

    fn mounted(&self, path: &str) -> Result<Option<Mount>> {
        if let Some(mount) = self.mount_at(path)? {
            return Ok(Some(mount));
        }
        if exists(path)?
            && fs::symlink_metadata(path)?.dev()
                != fs::metadata(Path::new(path).parent().context("Invalid mount path")?)?.dev()
        {
            return Ok(Some(Mount::Other));
        }
        Ok(None)
    }

    pub fn available(&self, path: &str) -> Result<()> {
        ensure!(
            self.mounted(path)?.is_none(),
            "{} {path}",
            tr("挂载点已占用", "Mount point already in use:")
        );
        if exists(path)? {
            let _dir = open_dir(path)?;
            ensure!(
                fs::read_dir(path)?.next().is_none(),
                "{} {path}",
                tr(
                    "不能挂载到非空目录",
                    "Refusing to mount over a nonempty directory:"
                )
            );
        }
        Ok(())
    }

    fn identity(
        &self,
        kind: DiskKind,
        path: &str,
        device: &str,
        check: MountCheck,
    ) -> Result<String> {
        self.check_mount(kind, path)?;
        match kind {
            DiskKind::Tmpfs => self.tmpfs_identity(path),
            // 停盘前直接用 diskutil 复核，避免原生查询回退后再查一次。
            DiskKind::Apfs if check == MountCheck::BeforeStop => {
                self.diskutil_identity(path, device)
            }
            DiskKind::Apfs => self.apfs_identity(path, device),
        }
    }

    fn verify_identity(&self, kind: DiskKind, state: &State, check: MountCheck) -> Result<()> {
        ensure!(
            self.identity(kind, &state.path, &state.device, check)? == state.identity()?,
            "Cannot proceed because the mount at {} has changed",
            state.path
        );
        Ok(())
    }

    pub fn create(&self, kind: DiskKind, disk: &Disk, boot: &str) -> Result<State> {
        self.log(
            Level::Debug,
            format_args!(
                "Creating {} ({} MiB, directory count: {})",
                kind.name(),
                disk.mib,
                disk.directories.len()
            ),
        );
        self.check_mount(kind, &disk.path)?;
        match kind {
            DiskKind::Tmpfs => self.create_tmpfs(disk, boot),
            DiskKind::Apfs => self.create_apfs(disk, boot),
        }
    }

    pub fn finish(&self, kind: DiskKind, state: &State) -> Result<()> {
        let directories = state
            .directories
            .as_ref()
            .context("Missing initialization snapshot")?;
        ensure!(
            state.needs_initialization()
                && self.current(kind, &state.boot)?.as_ref() == Some(state),
            "Could not verify the mount at {}",
            state.path
        );
        if kind == DiskKind::Tmpfs {
            self.timed("tmpfs permissions", || self.initialize_tmpfs(state))?;
        }
        self.timed("directories and marker", || {
            self.prepare_directories(&state.path, directories, state.exclude_from_spotlight)
        })?;
        if state.exclude_from_spotlight {
            self.verify_identity(kind, state, MountCheck::Normal)?;
            if let Err(error) = self.timed("mdutil", || {
                self.run(
                    kind.run_as(),
                    "/usr/bin/mdutil",
                    &["-i", "off", &state.path],
                )
            }) {
                self.log(
                    Level::Warn,
                    format_args!(
                        "{}: {error:#}",
                        tr(
                            "无法关闭 Spotlight 索引",
                            "Could not disable Spotlight indexing"
                        )
                    ),
                );
            }
        }
        self.record(
            kind,
            &State {
                phase: DiskPhase::Ready {
                    identity: state.identity()?.to_owned(),
                },
                directories: None,
                ..state.clone()
            },
        )?;
        Ok(())
    }

    pub fn stop(&self, kind: DiskKind, state: &State) -> Result<()> {
        ensure!(
            self.current_for(kind, &state.boot, MountCheck::BeforeStop)?
                .as_ref()
                == Some(state),
            "Unmount canceled because the disk state has changed"
        );
        match kind {
            DiskKind::Tmpfs => {
                self.unmount_tmpfs(&state.path)?;
                self.clean_tmpfs_mount_point(state);
            }
            DiskKind::Apfs => self.stop_apfs(state)?,
        }
        self.remove(kind.run_as(), &self.state_path(kind))?;
        self.log(
            Level::Info,
            format_args!("Stopped {} ({})", kind.name(), state.target()),
        );
        Ok(())
    }
}
