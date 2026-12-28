use super::{DiskKind, DiskPhase, State};
use crate::{
    config::Disk,
    system::{App, RunAs, exists},
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{fs, os::unix::fs::MetadataExt, path::Path};

const HDI: &str = "/usr/bin/hdiutil";
const DISK: &str = "/usr/sbin/diskutil";

#[derive(Deserialize)]
struct Volume {
    #[serde(rename = "MountPoint")]
    path: String,
    #[serde(rename = "FilesystemType")]
    kind: String,
    #[serde(rename = "APFSPhysicalStores")]
    stores: Vec<Store>,
    #[serde(rename = "VolumeUUID")]
    uuid: String,
}
#[derive(Deserialize)]
struct Store {
    #[serde(rename = "APFSPhysicalStore")]
    device: String,
}

#[derive(Deserialize)]
struct Images {
    images: Vec<Image>,
}
#[derive(Deserialize)]
struct Image {
    #[serde(rename = "image-path")]
    path: Option<String>,
    #[serde(rename = "system-entities", default)]
    entities: Vec<Entity>,
}
#[derive(Deserialize)]
struct Entity {
    #[serde(rename = "dev-entry")]
    device: Option<String>,
    #[serde(rename = "mount-point")]
    mount: Option<String>,
}

pub(super) fn valid_device(value: &str) -> bool {
    value
        .strip_prefix("/dev/disk")
        .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Clone, Copy, PartialEq)]
enum ImageCheck {
    Blank,
    PartitioningOrMounted,
}

impl App {
    pub(super) fn device_inode(&self, device: &str) -> Result<Option<u64>> {
        ensure!(valid_device(device), "Invalid RAM disk device identifier");
        let name = device
            .strip_prefix("/dev/")
            .context("Invalid device path")?;
        match fs::symlink_metadata(Path::new(&self.device_dir).join(name)) {
            Ok(meta) => Ok(Some(meta.ino())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn image(&self, state: &State, check: ImageCheck) -> Result<()> {
        let device = state.device.as_str();
        ensure!(valid_device(device), "Invalid RAM disk device identifier");
        ensure!(
            check != ImageCheck::Blank || state.raw_inode().is_some(),
            "Cannot proceed without the inode number for the new device {device}"
        );
        let uri = format!("ram://{}", state.mib * 2048);
        let info: Images =
            plist::from_bytes(&self.bytes(RunAs::InstallationOwner, HDI, &["info", "-plist"])?)?;
        ensure!(
            info.images
                .iter()
                .any(|img| img.path.as_deref() == Some(&uri)
                    && (check != ImageCheck::Blank
                        || (img.entities.len() == 1 && img.entities[0].mount.is_none()))
                    && img
                        .entities
                        .iter()
                        .any(|e| e.device.as_deref() == Some(device))),
            "Cannot proceed because the RAM disk image or partition state for {device} could not be verified"
        );
        if let Some(inode) = state.raw_inode() {
            ensure!(
                self.device_inode(device)? == Some(inode),
                "Device {device} has changed"
            );
        }
        Ok(())
    }

    pub(super) fn apfs_identity(&self, path: &str, device: &str) -> Result<String> {
        ensure!(valid_device(device), "Invalid RAM disk device identifier");
        let vol: Volume = plist::from_bytes(&self.bytes(
            RunAs::InstallationOwner,
            DISK,
            &["info", "-plist", path],
        )?)?;
        ensure!(
            vol.kind == "apfs" && vol.path == path && !vol.uuid.is_empty() && vol.stores.len() == 1,
            "The APFS volume does not match the expected configuration"
        );
        let prefix = format!("{}s", &device[5..]);
        ensure!(
            vol.stores[0]
                .device
                .strip_prefix(&prefix)
                .is_some_and(|n| !n.is_empty()
                    && !n.starts_with('0')
                    && n.bytes().all(|b| b.is_ascii_digit())),
            "The APFS physical store does not match the expected device"
        );
        Ok(vol.uuid)
    }

    fn detach(&self, state: &State, check: ImageCheck) -> Result<()> {
        self.image(state, check)?;
        self.run(RunAs::InstallationOwner, HDI, &["detach", &state.device])?;
        Ok(())
    }

    fn attach(&self, disk: &Disk) -> Result<String> {
        if exists(&disk.path)? {
            self.run(RunAs::InstallationOwner, "/bin/rmdir", &[&disk.path])?;
        }
        let output = self.run(
            RunAs::InstallationOwner,
            HDI,
            &["attach", "-nomount", &format!("ram://{}", disk.mib * 2048)],
        )?;
        output
            .split_whitespace()
            .next()
            .filter(|device| valid_device(device))
            .map(str::to_owned)
            .context("Could not identify the new RAM disk device")
    }

    pub(super) fn create_apfs(&self, disk: &Disk, boot: &str) -> Result<State> {
        let name = disk
            .volume_name
            .as_deref()
            .context("Missing APFS volume name")?;
        self.available(&disk.path)?;
        let device = self.attach(disk)?;
        let inode = self
            .device_inode(&device)?
            .with_context(|| format!("Could not find the new RAM disk device {device}"))?;
        let attached = State {
            boot: boot.into(),
            path: disk.path.clone(),
            device,
            mib: disk.mib,
            phase: DiskPhase::Attached { inode },
        };
        // 分区开始后映像可能已非空，回滚仍须核对最初的设备节点。
        let mut check = ImageCheck::Blank;
        let result = (|| -> Result<State> {
            self.record(DiskKind::Apfs, &attached)?;
            self.image(&attached, check)?;
            check = ImageCheck::PartitioningOrMounted;
            self.run(
                RunAs::InstallationOwner,
                DISK,
                &["partitionDisk", &attached.device, "GPT", "APFS", name, "0"],
            )?;
            let identity = self.identity(DiskKind::Apfs, &disk.path, &attached.device)?;
            let mounted = State {
                phase: DiskPhase::Initializing { identity },
                ..attached.clone()
            };
            self.record(DiskKind::Apfs, &mounted)?;
            Ok(mounted)
        })();
        match result {
            Ok(mounted) => Ok(mounted),
            Err(error) => {
                let cleanup = self
                    .detach(&attached, check)
                    .and_then(|_| {
                        self.remove(RunAs::InstallationOwner, &self.state_path(DiskKind::Apfs))
                    })
                    .with_context(|| format!("Check device {}", attached.device));
                if let Err(other) = cleanup {
                    bail!("{error:#}\nFailed to clean up the mount: {other:#}");
                }
                Err(error)
            }
        }
    }

    pub(super) fn stop_apfs(&self, state: &State) -> Result<()> {
        let check = if state.raw_inode().is_some() {
            ImageCheck::Blank
        } else {
            ImageCheck::PartitioningOrMounted
        };
        self.detach(state, check)
    }
}
