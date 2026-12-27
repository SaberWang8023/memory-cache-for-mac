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
    ensure!(m.is_dir(), "挂载点不是目录");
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
                != fs::metadata(Path::new(path).parent().context("路径无效")?)?.dev()
        {
            return Ok(Some(false));
        }
        Ok(None)
    }

    pub fn available(&self, path: &str) -> Result<()> {
        ensure!(self.mounted(path)?.is_none(), "挂载点已被占用 {path}");
        if exists(path)? {
            let _dir = open_dir(path)?;
            ensure!(
                fs::read_dir(path)?.next().is_none(),
                "拒绝覆盖非空目录 {path}"
            );
        }
        Ok(())
    }

    fn device_inode(&self, device: &str) -> Result<Option<u64>> {
        ensure!(valid_device(device), "RAM 设备编号无效");
        let name = device.strip_prefix("/dev/").context("设备路径无效")?;
        match fs::symlink_metadata(Path::new(&self.device_dir).join(name)) {
            Ok(meta) => Ok(Some(meta.ino())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn image(&self, s: &State, require_raw: bool) -> Result<()> {
        let device = s.device.as_str();
        ensure!(valid_device(device), "RAM 设备编号无效");
        ensure!(
            !require_raw || s.raw_inode.is_some(),
            "缺少新建设备 {device} 的节点身份，拒绝操作"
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
            "无法确认 {device} 的 RAM 映像或分区状态，拒绝操作"
        );
        if let Some(inode) = s.raw_inode {
            ensure!(
                self.device_inode(device)? == Some(inode),
                "设备 {device} 已变化"
            );
        }
        Ok(())
    }

    fn identity(&self, i: usize, path: &str, device: &str) -> Result<String> {
        self.check_mount(i, path, true)?;
        if i == TMP {
            ensure!(
                self.mounted(path)? == Some(true),
                "无法确认 tmpfs 挂载 {path}"
            );
            return fingerprint(&fs::symlink_metadata(path)?);
        }
        ensure!(valid_device(device), "RAM 设备编号无效");
        let vol: Volume = plist::from_bytes(&self.bytes(true, DISK, &["info", "-plist", path])?)?;
        ensure!(
            vol.kind == "apfs" && vol.path == path && !vol.uuid.is_empty() && vol.stores.len() == 1,
            "APFS 卷信息不匹配"
        );
        let prefix = format!("{}s", &device[5..]);
        ensure!(
            vol.stores[0]
                .device
                .strip_prefix(&prefix)
                .is_some_and(|n| !n.is_empty()
                    && !n.starts_with('0')
                    && n.bytes().all(|b| b.is_ascii_digit())),
            "APFS 底层设备不匹配"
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
        let s: State = toml::from_str(std::str::from_utf8(&bytes)?).context("运行记录损坏")?;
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
            "运行记录无效"
        );
        if let Some(inode) = s.raw_inode {
            ensure!(
                i == APFS && s.pending && s.id.is_empty(),
                "待清理设备记录无效"
            );
            self.check_mount(i, &s.path, false)?;
            let Some(actual) = self.device_inode(&s.device)? else {
                return Ok(None);
            };
            ensure!(inode == actual, "设备 {} 已变化，拒绝操作", s.device);
            return Ok(Some(s));
        }
        self.check_mount(i, &s.path, true)?;
        if self.mounted(&s.path)?.is_none() {
            ensure!(
                i != APFS || self.device_inode(&s.device)?.is_none(),
                "卷已离线但设备 {} 仍存在，请先核对设备或重启",
                s.device
            );
            return Ok(None);
        }
        ensure!(
            self.identity(i, &s.path, &s.device)? == s.id,
            "挂载身份已变化，拒绝操作 {}",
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
            .context("无法识别新建的 RAM 设备")
    }

    pub fn create(&self, i: usize, d: &Disk, boot: &str) -> Result<State> {
        self.log(
            Level::Debug,
            format_args!(
                "{} 准备创建 {} MiB，目录数 {}",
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
                .context("路径无效")?;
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
                        .context("找不到新建的 RAM 设备")?,
                );
                self.record(i, &state)?;
                self.image(&state, true)?;
                let name = d.volume_name.as_deref().context("缺少卷名")?;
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
                    .with_context(|| format!("请核对设备 {}", state.device))
            } else if self.identity(i, &d.path, "").is_ok_and(|id| id == state.id) {
                self.run(false, "/sbin/umount", &[&d.path]).map(|_| ())
            } else {
                Err(anyhow::anyhow!("身份未知，未卸载 {}", d.path))
            };
            if let Err(other) = cleanup {
                bail!("{e:#}，挂载清理失败，{other:#}");
            }
            return Err(e);
        }
        Ok(state)
    }

    pub fn finish(&self, i: usize, d: &Disk, s: &State) -> Result<()> {
        ensure!(
            d.path == s.path && d.mib == s.mib,
            "初始化未完成，请恢复原路径和容量或使用 restart"
        );
        ensure!(
            self.current(i, &s.boot)?.as_ref() == Some(s),
            "无法核实挂载 {}",
            d.path
        );
        if i == TMP {
            let dir = open_dir(&d.path)?;
            ensure!(fingerprint(&dir.metadata()?)? == s.id, "挂载身份已变化");
            dir.set_permissions(Permissions::from_mode(0o700))?;
            fchown(&dir, Some(self.uid), None)?;
        }
        for sub in &d.directories {
            self.dirs(&d.path, sub, true)?;
        }
        if d.exclude_from_spotlight {
            let marker = format!("{}/.metadata_never_index", d.path);
            if !exists(&marker)? && self.write(true, &marker, &[], 0o644).is_err() {
                self.log(Level::Warn, "未能创建索引标记");
            }
            ensure!(
                self.identity(i, &s.path, &s.device)? == s.id,
                "挂载身份已变化"
            );
            if let Err(e) = self.run(i == APFS, "/usr/bin/mdutil", &["-i", "off", &s.path]) {
                self.log(Level::Warn, format_args!("未能关闭 Spotlight 索引，{e}"));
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
            format_args!("{} 已启动 {} MiB {}", NAMES[i], s.mib, s.path),
        );
        Ok(())
    }

    pub fn stop(&self, i: usize, s: &State) -> Result<()> {
        ensure!(
            self.current(i, &s.boot)?.as_ref() == Some(s),
            "状态已变化，取消卸载"
        );
        if i == APFS {
            self.detach(s, s.raw_inode.is_some())?;
        } else {
            self.run(false, "/sbin/umount", &[&s.path])?;
        }
        self.remove(i == APFS, &self.state_path(i))?;
        self.log(
            Level::Info,
            format_args!("{} 已停止 {}", NAMES[i], s.target()),
        );
        Ok(())
    }
}
