mod apfs;
mod state;
mod tmpfs;

use crate::{
    config::{Disk, Level, relative},
    system::{App, RunAs, exists},
};
use anyhow::{Context, Result, ensure};
use state::DiskPhase;
pub use state::State;
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskKind {
    Tmpfs,
    Apfs,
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
        let rel = path
            .strip_prefix(&format!("{base}/"))
            .with_context(|| format!("The mount point must be under {base}"))?;
        relative(rel)?;
        ensure!(
            path.len() < 1024
                && (self == Self::Tmpfs || (!rel.contains('/') && !rel.starts_with('-'))),
            "Invalid mount path or volume name: {path}"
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

#[derive(PartialEq)]
enum Mount {
    Tmpfs,
    Other,
}

fn open_dir(path: &str) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_DIRECTORY)
        .open(path)?)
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
        let table = self.run(RunAs::Current, "/sbin/mount", &[])?;
        let needle = format!(" on {path} (");
        for line in table.lines() {
            if line.contains(&needle) {
                return Ok(Some(
                    if line.starts_with(&format!("tmpfs{needle}tmpfs,"))
                        || line == format!("tmpfs{needle}tmpfs)")
                    {
                        Mount::Tmpfs
                    } else {
                        Mount::Other
                    },
                ));
            }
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
            "Mount point already in use: {path}"
        );
        if exists(path)? {
            let _dir = open_dir(path)?;
            ensure!(
                fs::read_dir(path)?.next().is_none(),
                "Refusing to mount over a nonempty directory: {path}"
            );
        }
        Ok(())
    }

    fn identity(&self, kind: DiskKind, path: &str, device: &str) -> Result<String> {
        self.check_mount(kind, path)?;
        match kind {
            DiskKind::Tmpfs => self.tmpfs_identity(path),
            DiskKind::Apfs => self.apfs_identity(path, device),
        }
    }

    fn verify_identity(&self, kind: DiskKind, state: &State) -> Result<()> {
        ensure!(
            self.identity(kind, &state.path, &state.device)? == state.identity()?,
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

    pub fn finish(&self, kind: DiskKind, disk: &Disk, state: &State) -> Result<()> {
        ensure!(
            disk.path == state.path && disk.mib == state.mib,
            "Initialization is incomplete. Restore the original path and size or run 'ramdisk restart {}'.",
            kind.name()
        );
        ensure!(
            self.current(kind, &state.boot)?.as_ref() == Some(state),
            "Could not verify the mount at {}",
            disk.path
        );
        if kind == DiskKind::Tmpfs {
            self.initialize_tmpfs(state)?;
        }
        for sub in &disk.directories {
            self.create_dirs(&disk.path, sub)?;
        }
        if disk.exclude_from_spotlight {
            let marker = format!("{}/.metadata_never_index", disk.path);
            if !exists(&marker)?
                && self
                    .write(RunAs::InstallationOwner, &marker, &[], 0o644)
                    .is_err()
            {
                self.log(
                    Level::Warn,
                    "Could not create the .metadata_never_index file",
                );
            }
            self.verify_identity(kind, state)?;
            if let Err(e) = self.run(
                kind.run_as(),
                "/usr/bin/mdutil",
                &["-i", "off", &state.path],
            ) {
                self.log(
                    Level::Warn,
                    format_args!("Could not disable Spotlight indexing: {e}"),
                );
            }
        }
        self.record(
            kind,
            &State {
                phase: DiskPhase::Ready {
                    identity: state.identity()?.to_owned(),
                },
                ..state.clone()
            },
        )?;
        self.log(
            Level::Info,
            format_args!(
                "Started {} ({} MiB at {})",
                kind.name(),
                state.mib,
                state.path
            ),
        );
        Ok(())
    }

    pub fn stop(&self, kind: DiskKind, state: &State) -> Result<()> {
        ensure!(
            self.current(kind, &state.boot)?.as_ref() == Some(state),
            "Unmount canceled because the disk state has changed"
        );
        match kind {
            DiskKind::Tmpfs => self.unmount_tmpfs(&state.path)?,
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
