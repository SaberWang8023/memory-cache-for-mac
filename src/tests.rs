use super::*;
use crate::{
    config::{APFS, digest},
    system::{atomic, exists},
};
use std::{
    cell::RefCell,
    collections::HashSet,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    rc::Rc,
};
use tempfile::TempDir;

#[derive(Default)]
struct Mac {
    tmp: String,
    apfs: String,
    images: usize,
    attached: bool,
    uri: String,
    info_failures: usize,
    creates: usize,
    busy: bool,
    foreign: bool,
    changed: bool,
    wrong_store: bool,
    bad_format: bool,
    no_downloads: bool,
    fail_gui: bool,
    offline: bool,
    boot: u32,
    mem: u64,
    loaded: HashSet<String>,
}

impl Mac {
    fn command(&mut self, user: bool, cmd: &str, a: &[&str], root: &str) -> Result<Vec<u8>> {
        let mut out = String::new();
        match (cmd, a) {
            ("/usr/sbin/sysctl", ["-n", "hw.memsize"]) => out = (self.mem << 30).to_string(),
            ("/usr/sbin/sysctl", ["-n", "kern.bootsessionuuid"]) => out = self.boot.to_string(),
            ("/bin/mkdir", ["-m", "700", path]) => {
                assert!(user && path.starts_with(root));
                ensure!(
                    !self.no_downloads || !path.ends_with("/Downloads"),
                    "模拟目录创建失败"
                );
                fs::create_dir(path)?;
            }
            ("/bin/rmdir", [path]) => {
                assert!(user && path.starts_with(root));
                fs::remove_dir(path)?;
            }
            ("/sbin/mount", []) => {
                if !self.tmp.is_empty() {
                    out += &format!("tmpfs on {} (tmpfs, local)\n", self.tmp);
                }
                if !self.apfs.is_empty() {
                    out += &format!("/dev/disk4s1 on {} (apfs, local)\n", self.apfs);
                }
            }
            ("/sbin/mount_tmpfs", ["-i", "-s", size, path]) => {
                assert!(!user && size.ends_with('m') && path.starts_with(root));
                assert!(self.tmp.is_empty());
                self.tmp = path.to_string();
                self.creates += 1;
            }
            ("/sbin/umount", [path]) => {
                assert!(!user && path.starts_with(root));
                assert_eq!(*path, self.tmp);
                ensure!(!self.busy, "模拟磁盘忙");
                fs::remove_dir_all(path)?;
                self.tmp.clear();
            }
            ("/usr/bin/hdiutil", ["attach", "-nomount", uri]) => {
                assert!(user && !self.attached && uri.starts_with("ram://"));
                fs::File::create_new(format!("{root}/dev/disk42"))?;
                self.uri = uri.to_string();
                self.images += 1;
                self.attached = true;
                out = "/dev/disk42\t".into();
            }
            ("/usr/bin/hdiutil", ["info", "-plist"]) => {
                assert!(user && self.attached);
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
                assert!(user && self.attached);
                ensure!(!self.bad_format, "模拟分区失败");
                self.apfs = format!("{root}/Volumes/{name}");
                fs::create_dir(&self.apfs)?;
            }
            ("/usr/sbin/diskutil", ["info", "-plist", path]) => {
                assert!(user);
                assert_eq!(*path, self.apfs);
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
                assert!(user && self.attached && !self.foreign);
                ensure!(!self.busy, "模拟磁盘忙");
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
                if key.contains("com.saber") {
                    ensure!(self.loaded.contains(*key), "服务未加载");
                } else {
                    ensure!(!self.offline, "用户尚未登录");
                }
            }
            ("/bin/launchctl", ["bootout", key]) => {
                ensure!(self.loaded.remove(*key), "服务未加载");
            }
            ("/bin/launchctl", ["bootstrap", domain, path]) => {
                assert!(path.starts_with(root));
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
            _ => panic!("未模拟的命令 {cmd} {a:?}"),
        }
        Ok(out.into_bytes())
    }
}

struct Fixture {
    _dir: TempDir,
    app: App,
    mac: Rc<RefCell<Mac>>,
}

impl Fixture {
    fn new() -> Self {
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
            mock: Box::new(move |user, cmd, a| sys.borrow_mut().command(user, cmd, a, &root)),
        };
        Self {
            app,
            _dir: dir,
            mac,
        }
    }
    fn ready() -> Self {
        let f = Self::new();
        fs::create_dir_all(format!("{}/user", f.app.base)).unwrap();
        atomic(
            &format!("{}/owner.uid", f.app.base),
            uid().to_string().as_bytes(),
            0o644,
        )
        .unwrap();
        f.set("");
        f
    }
    fn set(&self, text: &str) {
        atomic(&self.app.config_path(), text.as_bytes(), 0o644).unwrap();
    }
    fn run(&mut self, args: &str) -> Result<bool> {
        self.app.manage(Request::parse(
            &args.split_whitespace().collect::<Vec<_>>(),
        )?)
    }
}

#[test]
fn defaults_and_capacity() -> Result<()> {
    let mut f = Fixture::new();
    for (mem, mib) in [(16, 512), (17, 1024), (48, 1024), (49, 2048)] {
        f.mac.borrow_mut().mem = mem;
        let c = f.app.parse(b"", true)?;
        assert_eq!(c.disks[TMP].mib, mib);
        assert!(c.disks[TMP].enabled && !c.disks[APFS].enabled);
    }
    f.app.tmpfs = false;
    let c = f.app.parse(b"", true)?;
    assert!(c.disks[APFS].enabled && !c.disks[TMP].enabled);
    assert!(f.app.parse(b"[tmpfs]\nenabled=true", true).is_err());
    f.app.tmpfs = true;
    f.mac.borrow_mut().mem = 16;
    f.app.parse(
        b"[tmpfs]\nsize='4G'\n[apfs]\nenabled=true\nsize='4096m'",
        true,
    )?;
    assert!(
        f.app
            .parse(
                b"[tmpfs]\nsize='4G'\n[apfs]\nenabled=true\nsize='4097m'",
                true
            )
            .is_err()
    );
    Ok(())
}

#[test]
fn strict_toml_and_paths() {
    let f = Fixture::new();
    for bad in [
        "{",
        "bad=true",
        "log_level='trace'",
        "[apfs]\nenabled=1",
        "[tmpfs]\nauto_start='true'",
        "[tmpfs]\nsize='1g'\nsize='1g'",
        "[apfs]\nmount_point='~/tmp'",
        "[tmpfs]\nvolume_name='bad'",
        "[apfs]\ndirectories=[1]",
        "[tmpfs]\npath='/'",
    ] {
        assert!(f.app.parse(bad.as_bytes(), true).is_err(), "{bad}");
    }
    for (key, values) in [
        (
            "tmpfs.size",
            vec!["0m", "08G", "1.5G", "1T", "1", "18446744073709551616G"],
        ),
        (
            "apfs.volume_name",
            vec!["/", "-force", ".", "..", "a/b", "a:b", ""],
        ),
        (
            "tmpfs.mount_point",
            vec!["~", "~/", "~/../tmp", "/Users/test", "~//etc"],
        ),
    ] {
        for value in values {
            let bad = format!("{key}='{value}'");
            assert!(f.app.parse(bad.as_bytes(), true).is_err(), "{bad}");
        }
    }
    for path in ["/", "../a", "a//b", "a/", "x:y", "   ", "~", "a/../b"] {
        assert!(
            f.app
                .parse(format!("apfs.directories=['{path}']").as_bytes(), true)
                .is_err()
        );
    }
}

#[test]
fn configuration_preserves_comments_backups_and_conflicts() -> Result<()> {
    let f = Fixture::ready();
    let path = f.app.config_path();
    let text = b"# test\nlog_level = 'warn'\n";
    f.app.save(&digest(b""), text)?;
    assert_eq!(f.app.raw()?, text);
    assert!(f.app.save(&digest(b""), b"").is_err());
    assert!(f.app.save(&digest(text), b"broken").is_err());
    f.app.save(&digest(text), b"")?;
    f.set("invalid");
    f.app.save(&digest(b"invalid"), b"")?;
    assert_eq!(fs::read(format!("{path}.bak"))?, text);
    assert_eq!(fs::read(format!("{path}.invalid"))?, b"invalid");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666))?;
    assert!(f.app.raw().is_err());
    fs::remove_file(&path)?;
    symlink(format!("{path}.bak"), &path)?;
    assert!(f.app.raw().is_err());
    Ok(())
}

#[test]
fn start_is_idempotent_and_stop_survives_bad_config() -> Result<()> {
    let mut f = Fixture::ready();
    f.set("[tmpfs]\nauto_start=false\ndirectories=['中文 名称/子目录','$(echo BAD)']");
    f.run("_auto tmpfs")?;
    assert!(f.mac.borrow().tmp.is_empty());
    f.app.admin = false;
    assert!(f.run("start")?);
    f.app.admin = true;
    f.run("start")?;
    f.run("start")?;
    assert_eq!(f.mac.borrow().creates, 1);
    for dir in ["中文 名称/子目录", "$(echo BAD)", ".metadata_never_index"] {
        assert!(exists(&format!("{}/{dir}", f.mac.borrow().tmp))?);
    }
    assert!(f.app.uninstall(true).is_err());
    f.set("bad");
    assert!(f.run("restart --yes").is_err());
    f.mac.borrow_mut().busy = true;
    assert!(f.run("stop --yes").is_err());
    assert!(exists(&f.app.state_path(TMP))?);
    f.mac.borrow_mut().busy = false;
    f.run("stop --yes")?;
    assert!(f.mac.borrow().tmp.is_empty());
    Ok(())
}

#[test]
fn foreign_mount_and_changed_identity_are_never_removed() -> Result<()> {
    let mut f = Fixture::ready();
    f.run("start")?;
    f.mac.borrow_mut().boot += 1;
    f.run("stop --yes")?;
    assert!(f.run("start").is_err());
    f.mac.borrow_mut().boot -= 1;
    let state = f.app.state_path(TMP);
    let content = fs::read_to_string(&state)?;
    fs::write(&state, content.replace("id = \"", "id = \"bad"))?;
    assert!(f.run("stop --yes").is_err());
    assert!(!f.mac.borrow().tmp.is_empty());
    Ok(())
}

#[test]
fn restart_protects_existing_data() -> Result<()> {
    let mut f = Fixture::ready();
    f.run("start")?;
    let busy = format!("{}/busy", f.app.home);
    fs::create_dir(&busy)?;
    fs::write(format!("{busy}/keep"), "保留")?;
    f.set("tmpfs.mount_point='~/busy'");
    assert!(f.run("restart --yes").is_err());
    symlink(&busy, format!("{}/link", f.app.home))?;
    f.set("tmpfs.mount_point='~/link/sub'");
    assert!(f.run("restart --yes").is_err());
    assert_eq!(f.mac.borrow().creates, 1);
    assert!(!f.mac.borrow().tmp.is_empty());
    Ok(())
}

#[test]
fn retry_partial_initialization() -> Result<()> {
    let mut f = Fixture::ready();
    f.mac.borrow_mut().no_downloads = true;
    f.set("apfs.enabled=true");
    assert!(f.run("start").is_err());
    let file = format!("{}/keep", f.mac.borrow().tmp);
    fs::write(&file, "保留")?;
    f.mac.borrow_mut().no_downloads = false;
    f.run("start")?;
    assert_eq!(fs::read_to_string(file)?, "保留");
    assert_eq!((f.mac.borrow().creates, f.mac.borrow().images), (1, 1));
    for i in [TMP, APFS] {
        assert!(!f.app.current(i, "0")?.unwrap().pending);
    }
    Ok(())
}

#[test]
fn apfs_safety_and_no_elevation() -> Result<()> {
    let mut f = Fixture::ready();
    f.app.admin = false;
    f.set("tmpfs.enabled=false\napfs.enabled=true");
    assert!(!f.run("_auto apfs")?);
    f.mac.borrow_mut().foreign = true;
    assert!(f.run("stop apfs --yes").is_err());
    f.mac.borrow_mut().foreign = false;
    f.mac.borrow_mut().changed = true;
    assert!(f.run("stop --yes").is_err());
    f.mac.borrow_mut().changed = false;
    f.mac.borrow_mut().wrong_store = true;
    assert!(f.run("stop --yes").is_err());
    f.mac.borrow_mut().wrong_store = false;
    f.set("tmpfs.enabled=false\napfs.enabled=true\napfs.volume_name='我的 缓存'");
    assert!(!f.run("restart apfs --yes")?);
    assert!(f.mac.borrow().apfs.ends_with("我的 缓存"));
    f.set("tmpfs.enabled=false");
    f.run("restart --yes")?;
    assert!(!f.mac.borrow().attached);
    Ok(())
}

#[test]
fn partial_failure_and_actual_capacity() -> Result<()> {
    let mut f = Fixture::ready();
    f.mac.borrow_mut().bad_format = true;
    f.set("apfs.enabled=true\napfs.size='6G'");
    assert!(f.run("start").is_err());
    assert!(!f.mac.borrow().attached);
    assert!(!f.mac.borrow().tmp.is_empty());
    f.mac.borrow_mut().bad_format = false;
    f.run("start")?;
    f.set("tmpfs.size='4G'");
    assert!(f.run("restart tmpfs --yes").is_err());
    assert_eq!(f.mac.borrow().creates, 1);
    assert!(f.mac.borrow().attached);
    Ok(())
}

#[test]
fn service_registration_rolls_back_and_preserves_config() -> Result<()> {
    let f = Fixture::new();
    f.mac.borrow_mut().fail_gui = true;
    assert!(f.app.install().is_err());
    assert!(f.mac.borrow().loaded.is_empty() && !exists(&f.app.binary())?);
    f.app.install()?;
    assert_eq!(f.mac.borrow().loaded.len(), 2);
    f.set("log_level='debug'");
    atomic(&f.app.binary(), b"old", 0o755)?;
    f.mac.borrow_mut().fail_gui = true;
    assert!(f.app.install().is_err());
    assert_eq!(fs::read(f.app.binary())?, b"old");
    assert_eq!(f.mac.borrow().loaded.len(), 2);
    f.app.uninstall(false)?;
    assert_eq!(f.app.raw()?, b"log_level='debug'");
    f.mac.borrow_mut().offline = true;
    f.app.install()?;
    assert_eq!(f.mac.borrow().loaded.len(), 1);
    let extra = format!("{}/user/keep", f.app.base);
    fs::write(&extra, "保留")?;
    assert!(f.app.uninstall(true).is_err());
    assert!(Path::new(&extra).exists() && exists(&f.app.config_path())?);
    fs::remove_file(extra)?;
    f.app.uninstall(true)?;
    assert!(!exists(&f.app.base)?);
    Ok(())
}

#[test]
fn cli_rejects_invalid_arguments() {
    for args in [
        "start --yes",
        "status x",
        "restart --yes --yes",
        "stop tmpfs apfs",
        "_auto",
        "config --yes",
        "uninstall --all",
        "setup --help-more",
    ] {
        assert!(
            cli(&args.split_whitespace().collect::<Vec<_>>()).is_err(),
            "{args}"
        );
    }
}

#[test]
fn malformed_or_linked_user_records_block_detach() -> Result<()> {
    let mut f = Fixture::ready();
    f.set("tmpfs.enabled=false\napfs.enabled=true");
    f.run("start")?;
    let path = f.app.state_path(APFS);
    let copy = format!("{path}.extra");
    fs::hard_link(&path, &copy)?;
    assert!(f.run("stop --yes").is_err());
    fs::remove_file(&path)?;
    symlink(&copy, &path)?;
    assert!(f.run("stop --yes").is_err());
    fs::remove_file(&path)?;
    fs::write(&path, "不是运行记录")?;
    assert!(f.run("stop --yes").is_err());
    assert!(f.mac.borrow().attached);
    Ok(())
}

#[test]
fn installation_rejects_unowned_directory_and_conflicting_service() -> Result<()> {
    let f = Fixture::new();
    fs::create_dir(&f.app.base)?;
    let other = format!("{}/unknown", f.app.base);
    fs::write(&other, "保留")?;
    assert!(f.app.install().is_err());
    assert_eq!(fs::read_to_string(&other)?, "保留");
    fs::remove_file(other)?;
    let plist = format!(
        "{}/LaunchDaemons/com.saberwang8023.ramdisk.plist",
        f.app.library
    );
    fs::write(&plist, "已有服务")?;
    assert!(f.app.install().is_err());
    assert_eq!(fs::read_to_string(plist)?, "已有服务");
    assert!(!exists(&f.app.binary())?);
    Ok(())
}

#[test]
fn lock_is_exclusive_and_released_on_close() -> Result<()> {
    let f = Fixture::ready();
    let held = f.app.lock()?;
    let other = fs::File::open(&f.app.base)?;
    assert!(matches!(
        other.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    drop(held);
    other.try_lock()?;
    Ok(())
}

#[test]
fn pending_disk_rejects_size_change_without_data_loss() -> Result<()> {
    let mut f = Fixture::ready();
    f.mac.borrow_mut().no_downloads = true;
    assert!(f.run("start").is_err());
    f.set("tmpfs.size='1G'");
    f.mac.borrow_mut().no_downloads = false;
    assert!(f.run("start").is_err());
    assert_eq!(f.mac.borrow().creates, 1);
    assert!(f.app.current(TMP, "0")?.unwrap().pending);
    Ok(())
}

#[test]
fn apfs_checks_minimum_before_stopping_live_volume() -> Result<()> {
    let mut f = Fixture::ready();
    f.set("tmpfs.enabled=false\napfs.enabled=true\napfs.size='9M'");
    f.run("start apfs")?;
    let keep = format!("{}/keep", f.mac.borrow().apfs);
    fs::write(&keep, "保留")?;
    for size in ["1M", "8m"] {
        f.set(&format!(
            "tmpfs.enabled=false\napfs.enabled=true\napfs.size='{size}'"
        ));
        assert!(f.app.load(true).is_err());
        assert!(f.run("restart apfs --yes").is_err());
        assert_eq!(fs::read_to_string(&keep)?, "保留");
    }
    assert_eq!(f.mac.borrow().images, 1);
    f.run("stop apfs --yes")?;
    Ok(())
}

#[test]
fn apfs_start_checks_only_selected_mount_path() -> Result<()> {
    let mut f = Fixture::ready();
    f.set("apfs.enabled=true");
    f.app.load(true)?;
    symlink(&f.app.home, format!("{}/tmpfs", f.app.home))?;
    assert!(f.app.load(true).is_err());
    assert!(f.run("start tmpfs").is_err());
    f.app.admin = false;
    for action in ["start apfs", "_auto apfs", "restart apfs --yes"] {
        assert!(!f.run(action)?);
        assert!(f.mac.borrow().attached);
        f.run("stop apfs --yes")?;
    }
    assert_eq!(f.mac.borrow().creates, 0);
    Ok(())
}

#[test]
fn apfs_rechecks_image_before_rolling_back_attach() -> Result<()> {
    let mut f = Fixture::ready();
    f.set("apfs.enabled=true");
    f.mac.borrow_mut().info_failures = 1;
    assert!(f.run("start apfs").is_err());
    assert!(!f.mac.borrow().attached);
    assert!(!exists(&f.app.state_path(APFS))?);
    f.run("start apfs")?;
    assert!(f.mac.borrow().attached);
    Ok(())
}

#[test]
fn interrupted_attach_remains_accounted_for_until_safe_cleanup() -> Result<()> {
    let mut f = Fixture::ready();
    f.set("apfs.enabled=true\napfs.size='6G'");
    f.mac.borrow_mut().info_failures = 2;
    assert!(f.run("start apfs").is_err());
    assert!(f.mac.borrow().attached);
    assert!(exists(&f.app.state_path(APFS))?);
    f.run("status apfs")?;
    assert!(f.run("start apfs").is_err());
    assert!(f.run("restart apfs --yes").is_err());
    assert!(f.app.uninstall(true).is_err());
    assert_eq!(f.mac.borrow().images, 1);
    f.set("tmpfs.size='4G'");
    assert!(f.run("start tmpfs").is_err());
    assert_eq!(f.mac.borrow().creates, 0);
    f.mac.borrow_mut().foreign = true;
    assert!(f.run("stop apfs --yes").is_err());
    f.mac.borrow_mut().foreign = false;
    f.mac.borrow_mut().apfs = "已有分区".into();
    assert!(f.run("stop apfs --yes").is_err());
    f.mac.borrow_mut().apfs.clear();
    assert!(f.mac.borrow().attached);
    f.set("无效配置");
    f.run("stop apfs --yes")?;
    assert!(!f.mac.borrow().attached);
    assert!(!exists(&f.app.state_path(APFS))?);
    Ok(())
}

#[test]
fn interrupted_attach_does_not_detach_reused_device_number() -> Result<()> {
    let mut f = Fixture::ready();
    f.set("apfs.enabled=true");
    f.mac.borrow_mut().info_failures = 2;
    assert!(f.run("start apfs").is_err());
    let node = f._dir.path().join("dev/disk42");
    fs::rename(&node, node.with_extension("old"))?;
    fs::File::create_new(&node)?;
    assert!(f.run("stop apfs --yes").is_err());
    assert!(f.mac.borrow().attached);
    Ok(())
}

#[test]
fn damaged_config_can_be_repaired_after_reinstall() -> Result<()> {
    let f = Fixture::new();
    f.app.install()?;
    f.set("broken");
    f.app.uninstall(false)?;
    f.app.install()?;
    assert!(f.mac.borrow().loaded.is_empty());
    protected(&f.app.binary(), false)?;
    assert_eq!(
        fs::read_to_string(format!("{}/version", f.app.base))?,
        VERSION
    );
    assert_eq!(f.app.raw()?, b"broken");
    f.app
        .save(&digest(b"broken"), f.app.template().as_bytes())?;
    assert_eq!(
        fs::read(format!("{}.invalid", f.app.config_path()))?,
        b"broken"
    );
    f.app.install()?;
    assert_eq!(f.mac.borrow().loaded.len(), 2);
    f.app.uninstall(false)?;
    fs::set_permissions(f.app.config_path(), fs::Permissions::from_mode(0o666))?;
    assert!(f.app.install().is_err());
    assert!(!exists(&f.app.binary())?);
    Ok(())
}
