use crate::{
    config::{Config, Level},
    disk::DiskKind,
    manager::ManageOutcome,
    system::{self, App, atomic, uid},
};
use anyhow::{Result, bail, ensure};
use std::{cell::RefCell, collections::HashSet, fs, rc::Rc};
use tempfile::TempDir;

#[derive(PartialEq)]
pub(crate) enum UnmountPoint {
    Replace,
    Populate,
    File,
}

#[derive(PartialEq)]
pub(crate) enum MountFailure {
    BeforeMount,
    AfterMount,
}

#[derive(PartialEq)]
pub(crate) enum Logout {
    DuringBootout,
    AfterBootout,
    DuringBootstrap,
}

#[derive(Default)]
pub(crate) struct Mac {
    pub(crate) tmp: String,
    pub(crate) unmount: Option<UnmountPoint>,
    pub(crate) disabled: bool,
    pub(crate) apfs: String,
    pub(crate) images: usize,
    pub(crate) diskutil_info_calls: usize,
    pub(crate) attached: bool,
    uri: String,
    pub(crate) info_failures: usize,
    pub(crate) fail_mount_query: bool,
    pub(crate) mount_failure: Option<MountFailure>,
    pub(crate) creates: usize,
    pub(crate) tmp_busy: bool,
    pub(crate) apfs_busy: bool,
    pub(crate) foreign: bool,
    pub(crate) changed: bool,
    pub(crate) wrong_store: bool,
    pub(crate) bad_format: bool,
    pub(crate) no_downloads: bool,
    pub(crate) batches: usize,
    pub(crate) fail_gui: bool,
    pub(crate) fail_gui_query: bool,
    pub(crate) offline: bool,
    pub(crate) logout: Option<Logout>,
    pub(crate) boot: u32,
    pub(crate) version: Option<String>,
    pub(crate) mem: u64,
    pub(crate) loaded: HashSet<String>,
}

impl Mac {
    fn command(
        &mut self,
        run_as: system::RunAs,
        cmd: &str,
        args: &[&str],
        root: &str,
    ) -> Result<Vec<u8>> {
        let as_owner = run_as == system::RunAs::InstallationOwner;
        let mut out = String::new();
        let (cmd, args) = match args {
            ["_mount-point", tail @ ..] if cmd.ends_with("/ramdisk") => ("_mount-point", tail),
            _ => (cmd, args),
        };
        match (cmd, args) {
            (binary, ["--version"]) if binary.starts_with(root) && binary.ends_with("/ramdisk") => {
                out = format!(
                    "ramdisk {}",
                    self.version.as_deref().unwrap_or(system::VERSION)
                );
            }
            ("hw.memsize", []) => out = (self.mem << 30).to_string(),
            ("kern.bootsessionuuid", []) => out = self.boot.to_string(),
            ("_mount-point", ["create", path]) => {
                assert!(as_owner && path.starts_with(root));
                out = crate::disk::tmpfs_mount_point(path, None)?.unwrap_or_default();
            }
            ("_mount-point", ["clean", path, id]) => {
                assert!(as_owner && path.starts_with(root));
                crate::disk::tmpfs_mount_point(path, Some(id))?;
            }
            ("/usr/bin/mdutil", ["-s", _]) => out = "Indexing disabled.".into(),
            ("_prepare", [path, flag, paths]) => {
                assert!(as_owner && path.starts_with(root));
                self.batches += 1;
                ensure!(
                    !self.no_downloads || !paths.split('\0').any(|p| p == "Downloads"),
                    "模拟目录创建失败"
                );
                if !system::prepare(path, paths, *flag == "marker")? {
                    out = "marker failed".into();
                }
            }
            ("/bin/mkdir", ["-m", "700", path]) => {
                assert!(as_owner && path.starts_with(root));
                fs::create_dir(path)?;
            }
            ("/bin/rmdir", [path]) => {
                assert!(as_owner && path.starts_with(root));
                fs::remove_dir(path)?;
            }
            ("mount_at", [path]) => {
                if self.tmp == *path {
                    if self.fail_mount_query {
                        self.fail_mount_query = false;
                        bail!("模拟挂载后首次查询失败");
                    }
                    out = "tmpfs".into();
                } else if self.apfs == *path {
                    out = "apfs".into();
                }
            }
            ("/sbin/mount_tmpfs", ["-i", "-s", size, path]) => {
                assert!(!as_owner && size.ends_with('m') && path.starts_with(root));
                assert!(self.tmp.is_empty());
                ensure!(
                    self.mount_failure != Some(MountFailure::BeforeMount),
                    "模拟挂载失败"
                );
                self.tmp = path.to_string();
                self.creates += 1;
                ensure!(
                    self.mount_failure != Some(MountFailure::AfterMount),
                    "模拟已挂载但命令返回失败"
                );
            }
            ("/sbin/umount", [path]) => {
                assert!(!as_owner && path.starts_with(root));
                assert_eq!(*path, self.tmp);
                ensure!(!self.tmp_busy, "模拟磁盘忙");
                for entry in fs::read_dir(path)? {
                    let entry = entry?;
                    if entry.file_type()?.is_dir() {
                        fs::remove_dir_all(entry.path())?
                    } else {
                        fs::remove_file(entry.path())?
                    }
                }
                match self.unmount.take() {
                    Some(UnmountPoint::Replace) => {
                        fs::rename(path, format!("{path}.old"))?;
                        fs::create_dir(path)?;
                    }
                    Some(UnmountPoint::Populate) => fs::write(format!("{path}/data"), b"keep")?,
                    Some(UnmountPoint::File) => {
                        fs::remove_dir(path)?;
                        fs::write(path, b"keep")?;
                    }
                    None => {}
                }
                self.tmp.clear();
            }
            ("/usr/bin/hdiutil", ["attach", "-nomount", uri]) => {
                assert!(as_owner && !self.attached && uri.starts_with("ram://"));
                fs::File::create_new(format!("{root}/dev/disk42"))?;
                self.uri = uri.to_string();
                self.images += 1;
                self.attached = true;
                out = "/dev/disk42\t".into();
            }
            ("/usr/bin/hdiutil", ["info", "-plist"]) => {
                assert!(as_owner && self.attached);
                if self.info_failures > 0 {
                    self.info_failures -= 1;
                    bail!("模拟映像查询失败");
                }
                let image = if self.foreign { "/other" } else { &self.uri };
                let partition = if self.apfs.is_empty() {
                    ""
                } else {
                    "<dict><key>dev-entry</key><string>/dev/disk42s1</string></dict>"
                };
                out = format!(
                    "<plist version=\"1.0\"><dict><key>images</key><array><dict><key>image-path</key><string>{image}</string><key>system-entities</key><array><dict><key>dev-entry</key><string>/dev/disk42</string></dict>{partition}</array></dict></array></dict></plist>"
                );
            }
            ("/usr/sbin/diskutil", ["partitionDisk", "/dev/disk42", "GPT", "APFS", name, "0"]) => {
                assert!(as_owner && self.attached);
                ensure!(!self.bad_format, "模拟分区失败");
                self.apfs = format!("{root}/Volumes/{name}");
                fs::create_dir(&self.apfs)?;
            }
            ("/usr/sbin/diskutil", ["info", "-plist", path]) => {
                assert!(as_owner);
                assert_eq!(*path, self.apfs);
                self.diskutil_info_calls += 1;
                let uuid = if self.changed { "other" } else { "uuid" };
                let dev = if self.wrong_store {
                    "disk420s2"
                } else {
                    "disk42s2"
                };
                out = format!(
                    "<plist version=\"1.0\"><dict><key>MountPoint</key><string>{path}</string><key>FilesystemType</key><string>apfs</string><key>VolumeUUID</key><string>{uuid}</string><key>APFSPhysicalStores</key><array><dict><key>APFSPhysicalStore</key><string>{dev}</string></dict></array></dict></plist>"
                );
            }
            ("/usr/bin/hdiutil", ["detach", "/dev/disk42"]) => {
                assert!(as_owner && self.attached && !self.foreign);
                ensure!(!self.apfs_busy, "模拟磁盘忙");
                if !self.apfs.is_empty() {
                    assert!(self.apfs.starts_with(root));
                    fs::remove_dir_all(&self.apfs)?;
                    self.apfs.clear();
                }
                fs::remove_file(format!("{root}/dev/disk42"))?;
                self.attached = false;
            }
            ("/usr/bin/mdutil", ["-i", "off", _]) => bail!("模拟索引不可用"),
            ("/bin/launchctl", ["print-disabled", _]) => {
                out = if self.disabled {
                    "disabled services = {\n\t\"com.saberwang8023.ramdisk\" => disabled\n}\n".into()
                } else {
                    "disabled services = {\n}\n".into()
                };
            }
            ("/bin/launchctl", ["print", key]) => {
                ensure!(
                    !self.fail_gui_query || !key.starts_with("gui/"),
                    "模拟查询异常"
                );
                if key.starts_with("gui/") && self.offline {
                    return Err(system::CommandExit(112).into());
                }
                if !self.loaded.contains(*key) {
                    return Err(system::CommandExit(113).into());
                }
                let parent = if key.starts_with("gui/") {
                    "Users/test/Library/LaunchAgents"
                } else {
                    "Library/LaunchDaemons"
                };
                out = format!(
                    "path = {root}/{parent}/com.saberwang8023.ramdisk.plist\nprogram = {root}/Library/Application Support/Ramdisk/ramdisk\n"
                );
            }
            ("/bin/launchctl", ["bootout", key]) => {
                ensure!(self.loaded.remove(*key), "服务未加载");
                if key.starts_with("gui/") {
                    match self.logout {
                        Some(Logout::DuringBootout) => {
                            self.offline = true;
                            bail!("模拟卸载服务时图形会话退出");
                        }
                        Some(Logout::AfterBootout) => self.offline = true,
                        _ => {}
                    }
                }
            }
            ("/bin/launchctl", ["bootstrap", domain, path]) => {
                assert!(path.starts_with(root));
                if domain.starts_with("gui/") {
                    assert!(!self.offline, "已知会话离线时不应加载服务");
                    if self.logout == Some(Logout::DuringBootstrap) {
                        self.offline = true;
                        bail!("模拟加载服务时图形会话退出");
                    }
                }
                let xml = plist::Value::from_file(path)?;
                let dict = xml.as_dictionary().unwrap();
                let args = dict["ProgramArguments"].as_array().unwrap();
                assert_eq!(args[1].as_string(), Some("_auto"));
                assert!(
                    args.windows(2)
                        .any(|pair| pair[0].as_string() == Some("--type")
                            && pair[1].as_string()
                                == Some(if *domain == "system" { "tmpfs" } else { "apfs" }))
                );
                assert!(dict["RunAtLoad"].as_boolean().is_some());
                if *domain != "system" && self.fail_gui {
                    self.fail_gui = false;
                    bail!("模拟注册失败");
                }
                let key = format!("{domain}/{}", dict["Label"].as_string().unwrap());
                ensure!(self.loaded.insert(key), "重复加载");
            }
            _ => panic!("未模拟的命令 {cmd} {args:?}"),
        }
        Ok(out.into_bytes())
    }
}

pub(crate) struct Fixture {
    pub(crate) dir: TempDir,
    pub(crate) app: App,
    pub(crate) mac: Rc<RefCell<Mac>>,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir
            .path()
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        for path in [
            "Library/LaunchDaemons",
            "Library/Logs",
            "Users/test",
            "Volumes",
            "dev",
            "Library/Application Support",
        ] {
            fs::create_dir_all(format!("{root}/{path}")).unwrap();
        }
        let mac = Rc::new(RefCell::new(Mac {
            mem: 16,
            ..Mac::default()
        }));
        let sys = mac.clone();
        let app = App {
            admin: true,
            uid: uid(),
            tmpfs: true,
            level: Level::Info,
            home: format!("{root}/Users/test"),
            base: format!("{root}/Library/Application Support/Ramdisk"),
            volumes: format!("{root}/Volumes"),
            device_dir: format!("{root}/dev"),
            library: format!("{root}/Library"),
            mock: Box::new(move |run_as, cmd, args| {
                sys.borrow_mut().command(run_as, cmd, args, &root)
            }),
        };
        Self { app, dir, mac }
    }

    pub(crate) fn ready() -> Self {
        let fixture = Self::new();
        fs::create_dir_all(format!("{}/user", fixture.app.base)).unwrap();
        atomic(
            &format!("{}/owner.uid", fixture.app.base),
            uid().to_string().as_bytes(),
            0o644,
        )
        .unwrap();
        fixture.set(&fixture.app.defaults(DiskKind::Tmpfs).unwrap());
        fixture
    }

    pub(crate) fn set(&self, config: &Config) {
        for kind in DiskKind::ALL {
            let path = self.app.service_path(kind);
            if kind != config.kind && fs::exists(&path).unwrap() {
                fs::remove_file(path).unwrap();
            }
        }
        let path = self.app.service_path(config.kind);
        fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
        atomic(&path, &self.app.service_xml(config).unwrap(), 0o644).unwrap();
        let domain = if config.kind == DiskKind::Tmpfs {
            "system".to_owned()
        } else {
            format!("gui/{}", self.app.uid)
        };
        self.mac.borrow_mut().loaded =
            HashSet::from([format!("{domain}/com.saberwang8023.ramdisk")]);
    }

    pub(crate) fn run(&mut self, args: &str) -> Result<ManageOutcome> {
        let args = args.split_whitespace().collect::<Vec<_>>();
        if let ["_auto", kind] = args.as_slice() {
            let config = self.app.load()?;
            if config.kind.name() == *kind {
                self.app.auto_start(&config)?;
            }
            return Ok(ManageOutcome::Done);
        }
        let crate::args::Command::Manage(request) = crate::args::parse(&args)? else {
            bail!("需要管理命令")
        };
        self.app.manage(request)
    }
}
