use crate::{
    config::{APFS, Disk, Level, NAMES, TMP},
    system::{App, exists, protected, read},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, Metadata, OpenOptions, Permissions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown},
    path::Path,
    time::UNIX_EPOCH,
};

const HDI: &str = "/usr/bin/hdiutil";
const DISK: &str = "/usr/sbin/diskutil";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    boot: String,
    pub path: String,
    device: String,
    id: String,
    pub mib: u64,
    pub pending: bool,
    // 尚无卷 UUID 时，用本次开机的 devfs 节点区分被复用的设备编号。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    raw_inode: Option<u64>,
}

impl State {
    pub fn interrupted_device(&self) -> Option<&str> {
        self.raw_inode.map(|_| self.device.as_str())
    }

    pub fn target(&self) -> &str {
        self.interrupted_device().unwrap_or(&self.path)
    }
}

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

fn valid_device(value: &str) -> bool {
    value
        .strip_prefix("/dev/disk")
        .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
}

fn fingerprint(m: &Metadata) -> Result<String> {
    ensure!(m.is_dir(), "The mount point is not a directory");
    Ok(format!(
        "{}:{}:{}",
        m.dev(),
        m.ino(),
        m.created()?.duration_since(UNIX_EPOCH)?.as_nanos()
    ))
}

fn open_dir(path: &str) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_DIRECTORY)
        .open(path)?)
}

impl App {
    pub fn state_path(&self, i: usize) -> String {
        format!(
            "{}/{}{}.toml",
            self.base,
            if i == APFS { "user/" } else { "" },
            NAMES[i]
        )
    }

    fn mounted(&self, path: &str) -> Result<Option<bool>> {
        let table = self.run(false, "/sbin/mount", &[])?;
        let needle = format!(" on {path} (");
        for line in table.lines() {
            if line.contains(&needle) {
                return Ok(Some(
                    line.starts_with(&format!("tmpfs{needle}tmpfs,"))
                        || line == format!("tmpfs{needle}tmpfs)"),
                ));
            }
        }
        if exists(path)?
            && fs::symlink_metadata(path)?.dev()
                != fs::metadata(Path::new(path).parent().context("Invalid mount path")?)?.dev()
        {
            return Ok(Some(false));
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

    fn device_inode(&self, device: &str) -> Result<Option<u64>> {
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

    fn image(&self, s: &State, require_raw: bool) -> Result<()> {
        let device = s.device.as_str();
        ensure!(valid_device(device), "Invalid RAM disk device identifier");
        ensure!(
            !require_raw || s.raw_inode.is_some(),
            "Cannot proceed without the inode number for the new device {device}"
        );
        let uri = format!("ram://{}", s.mib * 2048);
        let info: Images = plist::from_bytes(&self.bytes(true, HDI, &["info", "-plist"])?)?;
        ensure!(
            info.images
                .iter()
                .any(|img| img.path.as_deref() == Some(&uri)
                    && (!require_raw
                        || (img.entities.len() == 1 && img.entities[0].mount.is_none()))
                    && img
                        .entities
                        .iter()
                        .any(|e| e.device.as_deref() == Some(device))),
            "Cannot proceed because the RAM disk image or partition state for {device} could not be verified"
        );
        if let Some(inode) = s.raw_inode {
            ensure!(
                self.device_inode(device)? == Some(inode),
                "Device {device} has changed"
            );
        }
        Ok(())
    }

    fn identity(&self, i: usize, path: &str, device: &str) -> Result<String> {
        self.check_mount(i, path, true)?;
        if i == TMP {
            ensure!(
                self.mounted(path)? == Some(true),
                "Could not verify the tmpfs mount at {path}"
            );
            return fingerprint(&fs::symlink_metadata(path)?);
        }
        ensure!(valid_device(device), "Invalid RAM disk device identifier");
        let vol: Volume = plist::from_bytes(&self.bytes(true, DISK, &["info", "-plist", path])?)?;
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

    pub fn current(&self, i: usize, boot: &str) -> Result<Option<State>> {
        let file = self.state_path(i);
        if !exists(&file)? {
            return Ok(None);
        }
        let bytes = if i == TMP {
            protected(&file, false)?;
            read(&file, 16384)?
        } else {
            crate::system::read_user(&file, 16384, self.uid)?
        };
        let s: State = toml::from_str(std::str::from_utf8(&bytes)?)
            .context("Failed to parse the disk state file")?;
        if s.boot != boot {
            return Ok(None);
        }
        ensure!(
            s.mib > 0
                && s.mib < (1 << 52)
                && (if i == TMP {
                    s.device.is_empty()
                } else {
                    valid_device(&s.device)
                }),
            "Invalid disk state record"
        );
        if let Some(inode) = s.raw_inode {
            ensure!(
                i == APFS && s.pending && s.id.is_empty(),
                "Invalid state record for the device awaiting cleanup"
            );
            self.check_mount(i, &s.path, false)?;
            let Some(actual) = self.device_inode(&s.device)? else {
                return Ok(None);
            };
            ensure!(
                inode == actual,
                "Cannot proceed because device {} has changed",
                s.device
            );
            return Ok(Some(s));
        }
        self.check_mount(i, &s.path, true)?;
        if self.mounted(&s.path)?.is_none() {
            ensure!(
                i != APFS || self.device_inode(&s.device)?.is_none(),
                "The volume is offline, but device {} is still present. Verify the device or restart your Mac before continuing.",
                s.device
            );
            return Ok(None);
        }
        ensure!(
            self.identity(i, &s.path, &s.device)? == s.id,
            "Cannot proceed because the mount at {} has changed",
            s.path
        );
        Ok(Some(s))
    }

    fn record(&self, i: usize, s: &State) -> Result<()> {
        self.write(
            i == APFS,
            &self.state_path(i),
            toml::to_string(s)?.as_bytes(),
            0o644,
        )
    }

    fn detach(&self, s: &State, require_raw: bool) -> Result<()> {
        self.image(s, require_raw)?;
        self.run(true, HDI, &["detach", &s.device])?;
        Ok(())
    }

    fn attach(&self, d: &Disk) -> Result<String> {
        if exists(&d.path)? {
            self.run(true, "/bin/rmdir", &[&d.path])?;
        }
        let output = self.run(
            true,
            HDI,
            &["attach", "-nomount", &format!("ram://{}", d.mib * 2048)],
        )?;
        output
            .split_whitespace()
            .next()
            .filter(|s| valid_device(s))
            .map(str::to_owned)
            .context("Could not identify the new RAM disk device")
    }

    pub fn create(&self, i: usize, d: &Disk, boot: &str) -> Result<State> {
        self.log(
            Level::Debug,
            format_args!(
                "Creating {} ({} MiB, directory count: {})",
                NAMES[i],
                d.mib,
                d.directories.len()
            ),
        );
        self.check_mount(i, &d.path, true)?;
        if i == TMP {
            let sub = d
                .path
                .strip_prefix(&format!("{}/", self.home))
                .context("Invalid mount path")?;
            self.dirs(&self.home, sub, true)?;
        }
        self.available(&d.path)?;
        let device = if i == APFS {
            self.attach(d)?
        } else {
            self.run(
                false,
                "/sbin/mount_tmpfs",
                &["-i", "-s", &format!("{}m", d.mib), &d.path],
            )?;
            String::new()
        };
        let mut state = State {
            boot: boot.into(),
            path: d.path.clone(),
            device,
            id: String::new(),
            mib: d.mib,
            pending: true,
            raw_inode: None,
        };
        let mut partition_started = false;
        let result = (|| -> Result<()> {
            if i == APFS {
                state.raw_inode = Some(
                    self.device_inode(&state.device)?
                        .context("Could not find the new RAM disk device")?,
                );
                self.record(i, &state)?;
                self.image(&state, true)?;
                let name = d
                    .volume_name
                    .as_deref()
                    .context("Missing APFS volume name")?;
                partition_started = true;
                self.run(
                    true,
                    DISK,
                    &["partitionDisk", &state.device, "GPT", "APFS", name, "0"],
                )?;
            }
            state.id = self.identity(i, &d.path, &state.device)?;
            let mounted = State {
                raw_inode: None,
                ..state.clone()
            };
            self.record(i, &mounted)?;
            state = mounted;
            Ok(())
        })();
        if let Err(e) = result {
            let cleanup = if i == APFS {
                self.detach(&state, !partition_started)
                    .and_then(|_| self.remove(true, &self.state_path(i)))
                    .with_context(|| format!("Check device {}", state.device))
            } else if self.identity(i, &d.path, "").is_ok_and(|id| id == state.id) {
                self.run(false, "/sbin/umount", &[&d.path]).map(|_| ())
            } else {
                Err(anyhow::anyhow!(
                    "Skipped unmounting {} because the mount could not be verified",
                    d.path
                ))
            };
            if let Err(other) = cleanup {
                bail!("{e:#}\nFailed to clean up the mount: {other:#}");
            }
            return Err(e);
        }
        Ok(state)
    }

    pub fn finish(&self, i: usize, d: &Disk, s: &State) -> Result<()> {
        ensure!(
            d.path == s.path && d.mib == s.mib,
            "Initialization is incomplete. Restore the original path and size or run 'ramdisk restart {}'.",
            NAMES[i]
        );
        ensure!(
            self.current(i, &s.boot)?.as_ref() == Some(s),
            "Could not verify the mount at {}",
            d.path
        );
        if i == TMP {
            let dir = open_dir(&d.path)?;
            ensure!(
                fingerprint(&dir.metadata()?)? == s.id,
                "The mount has changed"
            );
            dir.set_permissions(Permissions::from_mode(0o700))?;
            fchown(&dir, Some(self.uid), None)?;
        }
        for sub in &d.directories {
            self.dirs(&d.path, sub, true)?;
        }
        if d.exclude_from_spotlight {
            let marker = format!("{}/.metadata_never_index", d.path);
            if !exists(&marker)? && self.write(true, &marker, &[], 0o644).is_err() {
                self.log(
                    Level::Warn,
                    "Could not create the .metadata_never_index file",
                );
            }
            ensure!(
                self.identity(i, &s.path, &s.device)? == s.id,
                "The mount has changed"
            );
            if let Err(e) = self.run(i == APFS, "/usr/bin/mdutil", &["-i", "off", &s.path]) {
                self.log(
                    Level::Warn,
                    format_args!("Could not disable Spotlight indexing: {e}"),
                );
            }
        }
        self.record(
            i,
            &State {
                pending: false,
                ..s.clone()
            },
        )?;
        self.log(
            Level::Info,
            format_args!("Started {} ({} MiB at {})", NAMES[i], s.mib, s.path),
        );
        Ok(())
    }

    pub fn stop(&self, i: usize, s: &State) -> Result<()> {
        ensure!(
            self.current(i, &s.boot)?.as_ref() == Some(s),
            "Unmount canceled because the disk state has changed"
        );
        if i == APFS {
            self.detach(s, s.raw_inode.is_some())?;
        } else {
            self.run(false, "/sbin/umount", &[&s.path])?;
        }
        self.remove(i == APFS, &self.state_path(i))?;
        self.log(
            Level::Info,
            format_args!("Stopped {} ({})", NAMES[i], s.target()),
        );
        Ok(())
    }
}
