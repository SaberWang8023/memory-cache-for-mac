use crate::{
    config::Level,
    manager::{ManageOutcome, Request},
    system::{self, App, atomic, uid},
};
use anyhow::{Result, bail, ensure};
use std::{cell::RefCell, collections::HashSet, fs, rc::Rc};
use tempfile::TempDir;

#[derive(PartialEq)]
pub(super) enum MountFailure {
    BeforeMount,
    AfterMount,
}

#[derive(PartialEq)]
pub(super) enum Logout {
    DuringBootout,
    AfterBootout,
    DuringBootstrap,
}

#[derive(Default)]
pub(super) struct Mac {
    pub(super) tmp: String,
    pub(super) apfs: String,
    pub(super) images: usize,
    pub(super) diskutil_info_calls: usize,
    pub(super) attached: bool,
    uri: String,
    pub(super) info_failures: usize,
    pub(super) fail_mount_query: bool,
    pub(super) mount_failure: Option<MountFailure>,
    pub(super) creates: usize,
    pub(super) tmp_busy: bool,
    pub(super) apfs_busy: bool,
    pub(super) foreign: bool,
    pub(super) changed: bool,
    pub(super) wrong_store: bool,
    pub(super) bad_format: bool,
    pub(super) no_downloads: bool,
    pub(super) batches: usize,
    pub(super) fail_gui: bool,
    pub(super) fail_gui_query: bool,
    pub(super) offline: bool,
    pub(super) logout: Option<Logout>,
    pub(super) boot: u32,
    pub(super) mem: u64,
    pub(super) loaded: HashSet<String>,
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
        match (cmd, args) {
            ("hw.memsize", []) => out = (self.mem << 30).to_string(),
            ("kern.bootsessionuuid", []) => out = self.boot.to_string(),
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
                fs::remove_dir_all(path)?;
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
                assert_eq!(
                    args[2].as_string(),
                    Some(if *domain == "system" { "tmpfs" } else { "apfs" })
                );
                assert_eq!(dict["RunAtLoad"].as_boolean(), Some(true));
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

pub(super) struct Fixture {
    pub(super) dir: TempDir,
    pub(super) app: App,
    pub(super) mac: Rc<RefCell<Mac>>,
}

impl Fixture {
    pub(super) fn new() -> Self {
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

    pub(super) fn ready() -> Self {
        let fixture = Self::new();
        fs::create_dir_all(format!("{}/user", fixture.app.base)).unwrap();
        atomic(
            &format!("{}/owner.uid", fixture.app.base),
            uid().to_string().as_bytes(),
            0o644,
        )
        .unwrap();
        fixture.set("");
        fixture
    }

    pub(super) fn set(&self, text: &str) {
        atomic(&self.app.config_path(), text.as_bytes(), 0o644).unwrap();
    }

    pub(super) fn run(&mut self, args: &str) -> Result<ManageOutcome> {
        self.app.manage(Request::parse(
            &args.split_whitespace().collect::<Vec<_>>(),
        )?)
    }
}
