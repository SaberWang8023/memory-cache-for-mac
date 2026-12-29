use super::{DiskKind, DiskPhase, State};
use crate::{
    config::Disk,
    system::{App, RunAs, exists},
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    ffi::{CStr, CString},
    fs,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
};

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

impl Volume {
    fn from_mount(path: &str) -> Option<Self> {
        unsafe extern "C" {
            fn ramdisk_apfs_volume(
                fd: libc::c_int,
                path: *const libc::c_char,
                uuid: *mut u8,
                store: *mut u8,
            ) -> bool;
        }
        let dir = super::open_dir(path).ok()?;
        let name = CString::new(path).ok()?;
        let mut uuid = [0u8; 37];
        let mut store = [0u8; 128];
        // 对应 SDK 的 uuid_string_t 和 io_name_t，指针和目录描述符在调用期间有效。
        if !unsafe {
            ramdisk_apfs_volume(
                dir.as_raw_fd(),
                name.as_ptr(),
                uuid.as_mut_ptr(),
                store.as_mut_ptr(),
            )
        } {
            return None;
        }
        fn field(value: &[u8]) -> Option<String> {
            let text = CStr::from_bytes_until_nul(value).ok()?;
            Some(text.to_str().ok()?.to_owned())
        }
        Some(Self {
            path: path.to_owned(),
            kind: "apfs".into(),
            uuid: field(&uuid)?,
            stores: vec![Store {
                device: field(&store)?,
            }],
        })
    }

    fn verify(self, path: &str, device: &str) -> Result<String> {
        ensure!(
            self.kind == "apfs"
                && self.path == path
                && !self.uuid.is_empty()
                && self.stores.len() == 1,
            "The APFS volume does not match the expected configuration"
        );
        ensure!(valid_device(device), "Invalid RAM disk device identifier");
        let prefix = format!("{}s", &device[5..]);
        ensure!(
            self.stores[0]
                .device
                .strip_prefix(&prefix)
                .is_some_and(|n| !n.is_empty()
                    && !n.starts_with('0')
                    && n.bytes().all(|b| b.is_ascii_digit())),
            "The APFS physical store does not match the expected device"
        );
        Ok(self.uuid)
    }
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
        // 管理员进程仍通过原有的降权路径查询用户卷。
        if !self.admin
            && !cfg!(test)
            && let Some(volume) = Volume::from_mount(path)
        {
            return volume.verify(path, device);
        }
        self.diskutil_identity(path, device)
    }

    fn diskutil_identity(&self, path: &str, device: &str) -> Result<String> {
        let volume: Volume = plist::from_bytes(&self.bytes(
            RunAs::InstallationOwner,
            DISK,
            &["info", "-plist", path],
        )?)?;
        volume.verify(path, device)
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
            // 普通用户查询可走原生路径，弹出前仍由 diskutil 独立核对卷和物理分区。
            // 管理员的 current 已经执行了降权查询。
            if !self.admin {
                ensure!(
                    self.diskutil_identity(&state.path, &state.device)? == state.identity()?,
                    "Cannot proceed because the mount at {} has changed",
                    state.path
                );
            }
            ImageCheck::PartitioningOrMounted
        };
        self.detach(state, check)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, os::unix::fs::symlink, process::Command};

    #[test]
    fn native_query_rejects_subdirectories_and_links() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().canonicalize()?;
        let link = path.join("link");
        symlink("/", &link)?;
        for candidate in [&path, &link] {
            assert!(Volume::from_mount(candidate.to_str().unwrap()).is_none());
        }
        Ok(())
    }

    #[test]
    #[ignore = "只读核对 RAMDISK_TEST_APFS_MOUNT 指定的单分区 APFS 卷"]
    fn native_query_matches_diskutil() -> Result<()> {
        let path = env::var("RAMDISK_TEST_APFS_MOUNT")?;
        ensure!(path.starts_with("/Volumes/"), "请提供卷挂载点的绝对路径");
        let result = Command::new(DISK)
            .args(["info", "-plist", &path])
            .output()?;
        ensure!(result.status.success(), "diskutil 查询失败");
        let reference: Volume = plist::from_bytes(&result.stdout)?;
        let native = Volume::from_mount(&path).context("无法通过原生接口确认此卷")?;
        assert_eq!(native.path, reference.path);
        assert_eq!(native.kind, reference.kind);
        assert_eq!(native.uuid, reference.uuid);
        assert_eq!(reference.stores.len(), 1);
        assert_eq!(native.stores[0].device, reference.stores[0].device);
        let (whole, _) = reference.stores[0].device.rsplit_once('s').unwrap();
        assert!(native.verify(&path, &format!("/dev/{whole}0")).is_err());
        Ok(())
    }
}
