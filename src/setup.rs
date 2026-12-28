use crate::{
    config::{APFS, NAMES, TMP},
    system::{App, VERSION, atomic, exists, protected, read},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    fs::{self, Permissions},
    os::unix::fs::{MetadataExt, PermissionsExt, chown},
    path::Path,
};

const LABEL: &str = "com.saberwang8023.ramdisk";
const LAUNCH: &str = "/bin/launchctl";

struct Service {
    domain: String,
    file: String,
    logs: String,
}

impl Service {
    fn key(&self) -> String {
        format!("{}/{LABEL}", self.domain)
    }
    fn log(&self, err: bool) -> String {
        format!(
            "{}/{}.{}log",
            self.logs,
            LABEL,
            if err { "err." } else { "" }
        )
    }
    fn xml(&self, exe: &str, i: usize) -> Result<Vec<u8>> {
        let mut dict = plist::Dictionary::new();
        dict.insert("Label".into(), LABEL.into());
        dict.insert("RunAtLoad".into(), true.into());
        dict.insert(
            "ProgramArguments".into(),
            plist::Value::Array(vec![exe.into(), "_auto".into(), NAMES[i].into()]),
        );
        dict.insert("StandardOutPath".into(), self.log(false).into());
        dict.insert("StandardErrorPath".into(), self.log(true).into());
        let mut bytes = Vec::new();
        plist::to_writer_xml(&mut bytes, &dict)?;
        Ok(bytes)
    }
}

struct Backup {
    path: String,
    user: bool,
    data: Option<Vec<u8>>,
    mode: u32,
}

impl App {
    fn services(&self) -> [Service; 2] {
        [
            Service {
                domain: "system".into(),
                file: format!("{}/LaunchDaemons/{LABEL}.plist", self.library),
                logs: format!("{}/Logs", self.library),
            },
            Service {
                domain: format!("gui/{}", self.uid),
                file: format!("{}/Library/LaunchAgents/{LABEL}.plist", self.home),
                logs: format!("{}/Library/Logs", self.home),
            },
        ]
    }

    fn verify_owner(&self) -> Result<()> {
        let path = format!("{}/owner.uid", self.base);
        protected(&path, false)?;
        ensure!(
            fs::read_to_string(path)?.trim() == self.uid.to_string(),
            "安装归属不匹配"
        );
        Ok(())
    }

    pub fn install(&self) -> Result<()> {
        ensure!(self.admin, "安装需要管理员权限");
        if !exists(&self.base)? {
            fs::create_dir(&self.base)?;
            if crate::system::uid() == 0 {
                chown(&self.base, None, Some(0))?;
            }
            fs::set_permissions(&self.base, Permissions::from_mode(0o755))?;
        }
        let _lock = self.lock()?;
        let owner = format!("{}/owner.uid", self.base);
        if !exists(&owner)? {
            ensure!(
                fs::read_dir(&self.base)?.next().is_none(),
                "安装目录已有未知文件，拒绝接管"
            );
            atomic(&owner, self.uid.to_string().as_bytes(), 0o644)?;
        }
        self.verify_owner()?;
        let config = self.config_path();
        if !exists(&config)? {
            atomic(&config, self.template().as_bytes(), 0o644)?;
        }
        // 文件归属和读取错误仍须中止安装。内容损坏时先部署用于修复配置的系统副本。
        let validation = self.parse(&self.raw()?, false);
        let user = format!("{}/user", self.base);
        if !exists(&user)? {
            fs::create_dir(&user)?;
            fs::set_permissions(&user, Permissions::from_mode(0o700))?;
            chown(&user, Some(self.uid), None)?;
        }
        let info = fs::symlink_metadata(&user)?;
        ensure!(
            info.is_dir() && info.uid() == self.uid && info.mode() & 0o022 == 0,
            "用户状态目录不安全"
        );
        self.dirs(&self.home, "Library/LaunchAgents", true)?;
        self.dirs(&self.home, "Library/Logs", true)?;
        let binary = read(env::current_exe()?.canonicalize()?, 128 << 20)?;
        self.deploy(&binary, validation.is_ok())?;
        if let Err(e) = validation {
            eprintln!(
                "已部署 ramdisk {VERSION}，配置无效，暂未加载服务：{e:#}\n请执行 ramdisk config 或 ramdisk config --reset 修复配置，再执行 ramdisk setup"
            );
            return Ok(());
        }
        println!(
            "已部署 ramdisk {VERSION}，配置位于 {config}\n自动启动由 launchd 异步执行，请运行 ramdisk status 查看结果"
        );
        Ok(())
    }

    fn online(&self, s: &Service) -> bool {
        s.domain == "system" || self.run(false, LAUNCH, &["print", &s.domain]).is_ok()
    }

    fn loaded(&self, s: &Service) -> bool {
        self.run(false, LAUNCH, &["print", &s.key()]).is_ok()
    }

    fn bootstrap(&self, s: &Service) -> Result<()> {
        self.run(false, LAUNCH, &["bootstrap", &s.domain, &s.file])?;
        Ok(())
    }

    fn bootout(&self, s: &Service) -> Result<()> {
        self.run(false, LAUNCH, &["bootout", &s.key()])?;
        Ok(())
    }

    fn deploy(&self, binary: &[u8], activate: bool) -> Result<()> {
        let services = self.services();
        let exe = self.binary();
        let mut backups = Vec::new();
        let mut stopped = Vec::new();
        let mut started = Vec::new();
        let fresh = !exists(&exe)?;
        let mut replace = |path: String, user: bool, data: &[u8], mode: u32| -> Result<()> {
            let old = if exists(&path)? {
                if !user {
                    protected(&path, false)?;
                }
                Some(if user {
                    crate::system::read_user(&path, 1024 * 1024, self.uid)?
                } else {
                    read(&path, 128 << 20)?
                })
            } else {
                None
            };
            self.write(user, &path, data, mode)?;
            backups.push(Backup {
                path,
                user,
                data: old,
                mode,
            });
            Ok(())
        };
        let result = (|| -> Result<()> {
            for (i, s) in services.iter().enumerate() {
                if fresh {
                    ensure!(
                        !exists(&s.file)? && !self.loaded(s),
                        "服务已存在，拒绝接管 {}",
                        s.file
                    );
                }
                if self.online(s) && self.loaded(s) {
                    self.bootout(s)?;
                    stopped.push(i);
                }
            }
            replace(exe.clone(), false, binary, 0o755)?;
            replace(
                format!("{}/version", self.base),
                false,
                VERSION.as_bytes(),
                0o644,
            )?;
            for (i, s) in services.iter().enumerate() {
                replace(s.file.clone(), i == APFS, &s.xml(&exe, i)?, 0o644)?;
            }
            for (i, s) in services.iter().enumerate() {
                if activate && self.online(s) {
                    self.bootstrap(s)?;
                    started.push(i);
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            let mut errors = Vec::new();
            let mut restore = |r: Result<()>| {
                if let Err(e) = r {
                    errors.push(format!("{e:#}"));
                }
            };
            for i in started {
                restore(self.bootout(&services[i]));
            }
            for b in backups.into_iter().rev() {
                restore(if let Some(bytes) = b.data {
                    self.write(b.user, &b.path, &bytes, b.mode)
                } else {
                    self.remove(b.user, &b.path)
                });
            }
            for i in stopped {
                restore(self.bootstrap(&services[i]));
            }
            if !errors.is_empty() {
                bail!("{error:#}，回滚不完整，{}", errors.join("，"));
            }
            return Err(error.context("部署失败，已回滚程序和服务"));
        }
        Ok(())
    }

    pub fn uninstall(&self, purge: bool) -> Result<()> {
        ensure!(self.admin, "卸载需要管理员权限");
        let _lock = self.lock()?;
        self.verify_owner()?;
        let boot = self.sysctl("kern.bootsessionuuid")?;
        for (i, name) in NAMES.iter().enumerate() {
            ensure!(
                self.current(i, &boot)?.is_none(),
                "{name} 正在运行，请先执行 ramdisk stop"
            );
        }
        let services = self.services();
        if exists(&self.binary())? {
            for s in &services {
                if self.online(s) && self.loaded(s) {
                    self.bootout(s)?;
                }
            }
            for (i, s) in services.iter().enumerate() {
                for file in [&s.file, &s.log(false), &s.log(true)] {
                    self.remove(i != TMP, file)?;
                }
            }
        }
        for i in [TMP, APFS] {
            self.remove(i == APFS, &self.state_path(i))?;
        }
        self.remove(false, &format!("{}/version", self.base))?;
        self.remove(false, &self.binary())?;
        let user = format!("{}/user", self.base);
        if exists(&user)? && fs::read_dir(&user)?.next().is_none() {
            fs::remove_dir(user)?;
        }
        if purge {
            let known = [
                "config.toml",
                "config.toml.bak",
                "config.toml.invalid",
                "owner.uid",
            ];
            for entry in fs::read_dir(&self.base)? {
                let path = entry?.path();
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .context("未知文件，保留归属和配置")?;
                ensure!(
                    known.contains(&name) && path.symlink_metadata()?.is_file(),
                    "发现未知文件，保留归属和配置，请检查 {}",
                    path.display()
                );
            }
            for name in known {
                self.remove(false, &format!("{}/{name}", self.base))?;
            }
            fs::remove_dir(Path::new(&self.base))?;
            println!("已卸载并清除配置和备份");
        } else {
            println!("已卸载，配置保留在 {}", self.config_path());
        }
        Ok(())
    }
}
