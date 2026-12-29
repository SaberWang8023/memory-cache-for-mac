use crate::{
    disk::DiskKind,
    system::{
        App, CommandExit, RunAs, VERSION, atomic, atomic_batch, exists, protected_file, read,
    },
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

#[derive(Clone, Copy, PartialEq)]
enum ServiceState {
    Loaded,
    Missing,
    Offline,
}

struct Service {
    kind: DiskKind,
    domain: String,
    file: String,
    logs: String,
}

impl Service {
    fn state(&self, result: Result<Vec<u8>>) -> Result<ServiceState> {
        let Err(error) = result else {
            return Ok(ServiceState::Loaded);
        };
        // launchctl print 用 113 表示服务不存在，112 表示目标域不存在。
        match error.downcast_ref::<CommandExit>() {
            Some(CommandExit(113)) => Ok(ServiceState::Missing),
            Some(CommandExit(112)) if self.kind == DiskKind::Apfs => Ok(ServiceState::Offline),
            _ => Err(error).with_context(|| format!("Could not query {}", self.key())),
        }
    }

    fn key(&self) -> String {
        format!("{}/{LABEL}", self.domain)
    }
    fn stdout_log(&self) -> String {
        format!("{}/{LABEL}.log", self.logs)
    }

    fn stderr_log(&self) -> String {
        format!("{}/{LABEL}.err.log", self.logs)
    }

    fn xml(&self, exe: &str) -> Result<Vec<u8>> {
        let mut dict = plist::Dictionary::new();
        dict.insert("Label".into(), LABEL.into());
        dict.insert("RunAtLoad".into(), true.into());
        dict.insert(
            "ProgramArguments".into(),
            plist::Value::Array(vec![exe.into(), "_auto".into(), self.kind.name().into()]),
        );
        dict.insert("StandardOutPath".into(), self.stdout_log().into());
        dict.insert("StandardErrorPath".into(), self.stderr_log().into());
        let mut bytes = Vec::new();
        plist::to_writer_xml(&mut bytes, &dict)?;
        Ok(bytes)
    }
}

struct Backup {
    path: String,
    run_as: RunAs,
    data: Option<Vec<u8>>,
    mode: u32,
}

impl Backup {
    fn capture(app: &App, path: &str, run_as: RunAs, mode: u32) -> Result<Self> {
        let data = if exists(path)? {
            Some(match run_as {
                RunAs::Current => {
                    protected_file(path)?;
                    read(path, 128 << 20)?
                }
                RunAs::InstallationOwner => crate::system::read_user(path, 1024 * 1024, app.uid)?,
            })
        } else {
            None
        };
        Ok(Self {
            path: path.into(),
            run_as,
            data,
            mode,
        })
    }
}

impl App {
    fn services(&self) -> [Service; 2] {
        [
            Service {
                kind: DiskKind::Tmpfs,
                domain: "system".into(),
                file: format!("{}/LaunchDaemons/{LABEL}.plist", self.library),
                logs: format!("{}/Logs", self.library),
            },
            Service {
                kind: DiskKind::Apfs,
                domain: format!("gui/{}", self.uid),
                file: format!("{}/Library/LaunchAgents/{LABEL}.plist", self.home),
                logs: format!("{}/Library/Logs", self.home),
            },
        ]
    }

    fn verify_owner(&self) -> Result<()> {
        let path = format!("{}/owner.uid", self.base);
        protected_file(&path)?;
        ensure!(
            fs::read_to_string(path)?.trim() == self.uid.to_string(),
            "The installation belongs to a different user"
        );
        Ok(())
    }

    pub fn install(&self) -> Result<()> {
        ensure!(self.admin, "Installation requires administrator privileges");
        if !exists(&self.base)? {
            fs::create_dir(&self.base)?;
            if crate::system::uid() == 0 {
                chown(&self.base, None, Some(0))?;
            }
            fs::set_permissions(&self.base, Permissions::from_mode(0o755))?;
        }
        let _lock = self.lock()?;
        let owner = format!("{}/owner.uid", self.base);
        let config = self.config_path();
        if !exists(&owner)? {
            ensure!(
                fs::read_dir(&self.base)?.next().is_none(),
                "Refusing to install because the installation directory contains unrecognized files"
            );
            atomic_batch(
                &[
                    (&owner, self.uid.to_string().as_bytes(), 0o644),
                    (&config, self.template().as_bytes(), 0o644),
                ],
                || {},
            )?;
        }
        self.verify_owner()?;
        if !exists(&config)? {
            atomic(&config, self.template().as_bytes(), 0o644)?;
        }
        // 文件归属和读取错误仍须中止安装。内容损坏时先部署用于修复配置的系统副本。
        let validation = self.parse(&self.raw()?);
        let user = format!("{}/user", self.base);
        if !exists(&user)? {
            fs::create_dir(&user)?;
            fs::set_permissions(&user, Permissions::from_mode(0o700))?;
            chown(&user, Some(self.uid), None)?;
        }
        let info = fs::symlink_metadata(&user)?;
        ensure!(
            info.is_dir() && info.uid() == self.uid && info.mode() & 0o022 == 0,
            "Unsafe user state directory"
        );
        self.create_dirs(&self.home, "Library/LaunchAgents")?;
        self.create_dirs(&self.home, "Library/Logs")?;
        let binary = read(env::current_exe()?.canonicalize()?, 128 << 20)?;
        self.deploy(&binary, validation.is_ok())?;
        if let Err(e) = validation {
            eprintln!(
                "Installed ramdisk {VERSION}. Services were not loaded because the configuration is invalid: {e:#}\nRun 'ramdisk config' to fix the configuration or 'ramdisk config --reset' to restore defaults. Then run 'ramdisk setup' again."
            );
            return Ok(());
        }
        println!(
            "Installed ramdisk {VERSION}. Configuration file: {config}\nlaunchd handles automatic startup in the background. Run 'ramdisk status' to check disk status."
        );
        Ok(())
    }

    fn service_state(&self, service: &Service) -> Result<ServiceState> {
        service.state(self.bytes(RunAs::Current, LAUNCH, &["print", &service.key()]))
    }

    fn service_states(&self) -> Result<[(Service, ServiceState); 2]> {
        let [daemon, agent] = self.services();
        let [system, gui] = self.query_pair(
            LAUNCH,
            [&["print", &daemon.key()], &["print", &agent.key()]],
        );
        let system = daemon.state(system)?;
        let gui = agent.state(gui)?;
        Ok([(daemon, system), (agent, gui)])
    }

    fn change_service(
        &self,
        service: &Service,
        args: &[&str],
        on_success: ServiceState,
    ) -> Result<ServiceState> {
        match self.run(RunAs::Current, LAUNCH, args) {
            Ok(_) => Ok(on_success),
            // 查询和执行之间也可能退出登录。只有确认图形会话已离线才跳过。
            Err(_)
                if service.kind == DiskKind::Apfs
                    && matches!(self.service_state(service), Ok(ServiceState::Offline)) =>
            {
                Ok(ServiceState::Offline)
            }
            Err(error) => Err(error),
        }
    }

    fn bootstrap(&self, service: &Service) -> Result<ServiceState> {
        if service.kind == DiskKind::Apfs && self.service_state(service)? == ServiceState::Offline {
            return Ok(ServiceState::Offline);
        }
        self.change_service(
            service,
            &["bootstrap", &service.domain, &service.file],
            ServiceState::Loaded,
        )
    }

    fn bootout(&self, service: &Service) -> Result<ServiceState> {
        self.change_service(service, &["bootout", &service.key()], ServiceState::Missing)
    }

    fn deploy(&self, binary: &[u8], activate: bool) -> Result<()> {
        let services = self.service_states()?;
        let exe = self.binary();
        let mut backups = Vec::new();
        let mut stopped = Vec::new();
        let mut started = Vec::new();
        let fresh = !exists(&exe)?;
        let mut applied = 0;
        let result = (|| -> Result<()> {
            for (service, state) in &services {
                if fresh {
                    ensure!(
                        !exists(&service.file)? && *state != ServiceState::Loaded,
                        "Refusing to take over an existing service: {}",
                        service.file
                    );
                }
                if *state == ServiceState::Loaded && self.bootout(service)? == ServiceState::Missing
                {
                    stopped.push(service);
                }
            }
            let [(daemon, _), (agent, _)] = &services;
            ensure!(
                daemon.kind == DiskKind::Tmpfs && agent.kind == DiskKind::Apfs,
                "服务部署顺序错误"
            );
            let version = format!("{}/version", self.base);
            let daemon_xml = daemon.xml(&exe)?;
            let system_files: [(&str, &[u8], u32); 3] = [
                (&exe, binary, 0o755),
                (&version, VERSION.as_bytes(), 0o644),
                (&daemon.file, &daemon_xml, 0o644),
            ];
            for (path, _, mode) in system_files {
                backups.push(Backup::capture(self, path, RunAs::Current, mode)?);
            }
            atomic_batch(&system_files, || applied += 1)?;

            // 用户目录仍由新部署的程序降权写入，不能与系统文件一起由 root 打开。
            let owner = RunAs::InstallationOwner;
            backups.push(Backup::capture(self, &agent.file, owner, 0o644)?);
            self.write(owner, &agent.file, &agent.xml(&exe)?, 0o644)?;
            applied += 1;
            for (service, _) in &services {
                if activate && self.bootstrap(service)? == ServiceState::Loaded {
                    started.push(service);
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            let mut errors = Vec::new();
            let mut restore = |result: Result<()>| {
                if let Err(e) = result {
                    errors.push(format!("{e:#}"));
                }
            };
            for service in started {
                restore(self.bootout(service).map(|_| ()));
            }
            for backup in backups.into_iter().take(applied).rev() {
                restore(if let Some(bytes) = backup.data {
                    self.write(backup.run_as, &backup.path, &bytes, backup.mode)
                } else {
                    self.remove(backup.run_as, &backup.path)
                });
            }
            for service in stopped {
                restore(self.bootstrap(service).map(|_| ()));
            }
            if !errors.is_empty() {
                bail!("{error:#}\nRollback was incomplete: {}", errors.join("\n"));
            }
            return Err(error.context(
                "Deployment failed. The program and services were restored to their previous state",
            ));
        }
        Ok(())
    }

    pub fn uninstall(&self, purge: bool) -> Result<()> {
        ensure!(
            self.admin,
            "Uninstallation requires administrator privileges"
        );
        let _lock = self.lock()?;
        self.verify_owner()?;
        let boot = self.boot_session()?;
        for kind in DiskKind::ALL {
            let name = kind.name();
            ensure!(
                self.current(kind, &boot)?.is_none(),
                "{name} is still running. Run 'ramdisk stop' first."
            );
        }
        if exists(&self.binary())? {
            let services = self.service_states()?;
            for (service, state) in &services {
                if *state == ServiceState::Loaded {
                    self.bootout(service)?;
                }
            }
            for (service, _) in &services {
                for file in [&service.file, &service.stdout_log(), &service.stderr_log()] {
                    self.remove(service.kind.run_as(), file)?;
                }
            }
        }
        for kind in DiskKind::ALL {
            self.remove(kind.run_as(), &self.state_path(kind))?;
        }
        self.remove(RunAs::Current, &format!("{}/version", self.base))?;
        self.remove(RunAs::Current, &self.binary())?;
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
                    .context("Unrecognized file name. Ownership information and configuration were preserved.")?;
                ensure!(
                    known.contains(&name) && path.symlink_metadata()?.is_file(),
                    "Unrecognized file. Ownership information and configuration were preserved. Check {}",
                    path.display()
                );
            }
            for name in known {
                self.remove(RunAs::Current, &format!("{}/{name}", self.base))?;
            }
            fs::remove_dir(Path::new(&self.base))?;
            println!("Uninstalled ramdisk and removed the configuration and backups.");
        } else {
            println!(
                "Uninstalled ramdisk. The configuration was preserved at {}",
                self.config_path()
            );
        }
        Ok(())
    }
}
