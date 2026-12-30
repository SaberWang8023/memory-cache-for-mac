mod logs;

use crate::{
    config::{Config, SCHEMA},
    disk::{DiskKind, LiveDisk},
    i18n::tr,
    system::{
        App, CommandExit, RunAs, atomic, exists, protected_dir, protected_file, read, read_user,
    },
};
use anyhow::{Context, Result, bail, ensure};
use plist::{Dictionary, Value};
use std::{
    env,
    fs::{self, Permissions},
    os::unix::fs::{MetadataExt, PermissionsExt, chown},
};

const LABEL: &str = "com.saberwang8023.ramdisk";
const LAUNCH: &str = "/bin/launchctl";
const PLIST_LIMIT: u64 = 1024 * 1024;
const BINARY_LIMIT: u64 = 128 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ServiceState {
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
    fn identity(&self) -> Result<String> {
        let meta = fs::symlink_metadata(&self.file)?;
        let birth = meta
            .created()?
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        Ok(format!("{}:{}:{birth}", meta.dev(), meta.ino()))
    }

    fn key(&self) -> String {
        format!("{}/{LABEL}", self.domain)
    }

    fn log(&self) -> String {
        format!("{}/{LABEL}.log", self.logs)
    }

    fn archive(&self) -> String {
        format!("{}.1", self.log())
    }

    fn definition(&self, exe: &str, config: &Config) -> Dictionary {
        let args = std::iter::once(exe.to_owned()).chain(config.arguments());
        let mut dict = Dictionary::new();
        dict.insert("Label".into(), LABEL.into());
        dict.insert("RunAtLoad".into(), config.disk.auto_start.into());
        dict.insert(
            "ProgramArguments".into(),
            Value::Array(args.map(Value::String).collect()),
        );
        dict.insert("StandardOutPath".into(), self.log().into());
        dict.insert("StandardErrorPath".into(), self.log().into());
        dict
    }

    fn identify(&self, bytes: &[u8], exe: &str) -> Result<Dictionary> {
        let identify = || -> Result<Dictionary> {
            let dict: Dictionary = plist::from_bytes(bytes)?;
            ensure!(dict.get("Label").and_then(Value::as_string) == Some(LABEL));
            ensure!(dict.keys().all(|key| matches!(
                key.as_str(),
                "Label"
                    | "ProgramArguments"
                    | "RunAtLoad"
                    | "StandardOutPath"
                    | "StandardErrorPath"
            )));
            let args = dict
                .get("ProgramArguments")
                .and_then(Value::as_array)
                .context("ProgramArguments")?;
            let args: Vec<&str> = args
                .iter()
                .map(|arg| arg.as_string().context("ProgramArguments"))
                .collect::<Result<_>>()?;
            let [
                program,
                "_auto",
                "--schema-version",
                schema,
                "--type",
                kind,
                ..,
            ] = args.as_slice()
            else {
                bail!("ProgramArguments");
            };
            ensure!(*program == exe && *kind == self.kind.name());
            ensure!(
                *schema == SCHEMA,
                "{}",
                tr(
                    "服务配置格式版本未知。",
                    "Unknown service configuration schema."
                )
            );
            Ok(dict)
        };
        let dict = identify().with_context(|| {
            format!(
                "{} {}",
                tr(
                    "无法确认服务文件归属。",
                    "The service file could not be identified."
                ),
                self.file
            )
        })?;
        Ok(dict)
    }

    fn state(&self, app: &App, result: Result<Vec<u8>>) -> Result<ServiceState> {
        let key = self.key();
        match result {
            Ok(output) => {
                let text = std::str::from_utf8(&output)?;
                let setting = |field: &str| {
                    let mut values = text.lines().filter_map(|line| {
                        let (name, value) = line.trim().split_once(" = ")?;
                        (name == field).then_some(value)
                    });
                    let first = values.next()?;
                    values.next().is_none().then_some(first)
                };
                // launchctl print 的文本可能随系统变化。无法识别时停止管理该服务。
                ensure!(
                    setting("path") == Some(self.file.as_str())
                        && setting("program") == Some(app.binary().as_str()),
                    "{} {key}",
                    tr(
                        "无法确认已加载服务的来源。",
                        "Could not verify the origin of the loaded service."
                    )
                );
                Ok(ServiceState::Loaded)
            }
            Err(error) => match error.downcast_ref::<CommandExit>() {
                Some(CommandExit(113)) => Ok(ServiceState::Missing),
                Some(CommandExit(112)) if self.kind == DiskKind::Apfs => Ok(ServiceState::Offline),
                _ => Err(error).with_context(|| {
                    format!("{} {key}", tr("无法查询服务。", "Could not query service."))
                }),
            },
        }
    }
}

fn xml(dict: &Dictionary) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    plist::to_writer_xml(&mut bytes, dict)?;
    ensure!(
        bytes.len() as u64 <= PLIST_LIMIT,
        "{}",
        tr(
            "生成的服务配置过大。",
            "The generated service configuration is too large."
        )
    );
    Ok(bytes)
}

struct Snapshot {
    service: Service,
    state: ServiceState,
    bytes: Option<Vec<u8>>,
    definition: Option<Dictionary>,
    changed_file: bool,
    stopped: bool,
}

fn verify_expected(
    snapshots: &[Snapshot; 2],
    expected: Option<&(DiskKind, Vec<u8>)>,
) -> Result<()> {
    for snapshot in snapshots {
        let bytes = expected
            .filter(|(kind, _)| *kind == snapshot.service.kind)
            .map(|(_, bytes)| bytes);
        ensure!(
            bytes == snapshot.bytes.as_ref(),
            tr(
                "服务配置已变化，请重试。",
                "Service configuration changed. Please retry."
            )
        );
    }
    Ok(())
}

impl Snapshot {
    fn guarded_definition(&self, definition: &Dictionary) -> Result<Vec<u8>> {
        let mut guarded = definition.clone();
        guarded.insert("RunAtLoad".into(), false.into());
        // 修复配置时，回滚只加载使用受管日志路径的临时定义。
        guarded.insert("StandardOutPath".into(), self.service.log().into());
        guarded.insert("StandardErrorPath".into(), self.service.log().into());
        xml(&guarded)
    }
}

impl App {
    fn service(&self, kind: DiskKind) -> Service {
        match kind {
            DiskKind::Tmpfs => Service {
                kind,
                domain: "system".into(),
                file: format!("{}/LaunchDaemons/{LABEL}.plist", self.library),
                logs: format!("{}/Logs", self.library),
            },
            DiskKind::Apfs => Service {
                kind,
                domain: format!("gui/{}", self.uid),
                file: format!("{}/Library/LaunchAgents/{LABEL}.plist", self.home),
                logs: format!("{}/Library/Logs", self.home),
            },
        }
    }

    #[cfg(test)]
    pub fn service_path(&self, kind: DiskKind) -> String {
        self.service(kind).file
    }

    pub fn service_xml(&self, config: &Config) -> Result<Vec<u8>> {
        xml(&self.service(config.kind).definition(&self.binary(), config))
    }

    fn service_state(&self, service: &Service) -> Result<ServiceState> {
        let result = self.bytes(RunAs::Current, LAUNCH, &["print", &service.key()]);
        service.state(self, result)
    }

    pub fn registration(&self, kind: DiskKind) -> Result<ServiceState> {
        self.service_state(&self.service(kind))
    }

    pub fn service_loaded(&self, kind: DiskKind) -> Result<bool> {
        Ok(self.registration(kind)? == ServiceState::Loaded)
    }

    #[cfg(test)]
    pub fn service_offline(&self, kind: DiskKind) -> Result<bool> {
        Ok(self.service_state(&self.service(kind))? == ServiceState::Offline)
    }

    fn disabled(&self, service: &Service) -> Result<Option<bool>> {
        let output = match self.run(RunAs::Current, LAUNCH, &["print-disabled", &service.domain]) {
            Ok(output) => output,
            Err(_)
                if service.kind == DiskKind::Apfs
                    && matches!(self.service_state(service), Ok(ServiceState::Offline)) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let mut lines = output
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty());
        let mut disabled = false;
        ensure!(
            lines.next() == Some("disabled services = {"),
            "{}",
            tr(
                "无法确认服务禁用状态。",
                "Could not verify whether the service is disabled."
            )
        );
        let label = format!("\"{LABEL}\"");
        for line in lines {
            if line == "}" {
                return Ok(Some(disabled));
            }
            let (key, value) = line.split_once(" => ").context(tr(
                "无法读取服务禁用状态。",
                "Could not read the service disable state.",
            ))?;
            if key == label {
                disabled = match value {
                    "disabled" => true,
                    "enabled" => false,
                    _ => bail!(
                        "{}",
                        tr("未知的服务禁用状态。", "Unknown service disable state.")
                    ),
                };
            }
        }
        bail!(
            "{}",
            tr(
                "服务禁用状态输出不完整。",
                "Incomplete service disable state."
            )
        )
    }

    pub fn service_disabled(&self, kind: DiskKind) -> Result<bool> {
        self.disabled(&self.service(kind))?.context(tr(
            "图形会话离线时无法读取服务禁用状态。",
            "Service disable state is unavailable while the GUI session is offline.",
        ))
    }

    fn change_service(
        &self,
        service: &Service,
        args: &[&str],
        expected: ServiceState,
    ) -> Result<ServiceState> {
        match self.run(RunAs::Current, LAUNCH, args) {
            Ok(_) => Ok(expected),
            Err(error) => match self.service_state(service) {
                Ok(ServiceState::Offline) if service.kind == DiskKind::Apfs => {
                    Ok(ServiceState::Offline)
                }
                Ok(ServiceState::Missing) if expected == ServiceState::Missing => {
                    Ok(ServiceState::Missing)
                }
                _ => Err(error),
            },
        }
    }

    fn bootout(&self, service: &Service) -> Result<ServiceState> {
        self.change_service(service, &["bootout", &service.key()], ServiceState::Missing)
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

    fn check_owner(&self) -> Result<()> {
        ensure!(
            self.admin,
            "{}",
            tr(
                "部署需要管理员权限。",
                "Administrator privileges are required for deployment."
            )
        );
        protected_dir(&self.base)?;
        let owner = format!("{}/owner.uid", self.base);
        protected_file(&owner)?;
        ensure!(
            std::str::from_utf8(&read(owner, 32)?)?.trim() == self.uid.to_string(),
            "{}",
            tr(
                "安装归属于另一账户。",
                "The installation belongs to another account."
            )
        );
        Ok(())
    }

    fn user_state_directory(&self) -> String {
        format!("{}/user", self.base)
    }

    fn check_user_directory(&self, path: &str) -> Result<()> {
        let info = fs::symlink_metadata(path)?;
        ensure!(
            info.is_dir() && info.uid() == self.uid && info.mode() & 0o022 == 0,
            "{} {path}",
            tr(
                "安装账户目录的类型、归属或权限不安全。",
                "Unsafe installation account directory type, owner, or permissions."
            )
        );
        Ok(())
    }

    fn ensure_user_state_directory(&self) -> Result<()> {
        let user = self.user_state_directory();
        if !exists(&user)? {
            fs::create_dir(&user)?;
            fs::set_permissions(&user, Permissions::from_mode(0o700))?;
            chown(&user, Some(self.uid), None)?;
        }
        self.check_user_directory(&user)
    }

    fn check_service_directories(&self, service: &Service) -> Result<()> {
        match service.kind {
            DiskKind::Tmpfs => {
                protected_dir(&self.library)?;
                protected_dir(&format!("{}/LaunchDaemons", self.library))?;
                protected_dir(&service.logs)?;
            }
            DiskKind::Apfs => {
                self.check_dirs(&self.home, "Library/LaunchAgents")?;
                self.check_dirs(&self.home, "Library/Logs")?;
            }
        }
        Ok(())
    }

    pub fn read_definition(&self, kind: DiskKind) -> Result<Option<Vec<u8>>> {
        self.existing_plist(&self.service(kind))
    }

    fn existing_plist(&self, service: &Service) -> Result<Option<Vec<u8>>> {
        if !exists(&service.file)? {
            return Ok(None);
        }
        match service.kind {
            DiskKind::Tmpfs => {
                protected_file(&service.file)?;
                Ok(Some(read(&service.file, PLIST_LIMIT)?))
            }
            DiskKind::Apfs => {
                self.check_managed_file(DiskKind::Apfs, &service.file)?;
                Ok(Some(read_user(&service.file, PLIST_LIMIT, self.uid)?))
            }
        }
    }

    // 安装归属的扩展属性只保存文件身份，不保存配置。保留历史后端用于限定日志清理范围。
    fn service_marker(&self, kind: DiskKind) -> Result<Option<String>> {
        let owner = fs::File::open(format!("{}/owner.uid", self.base))?;
        let key = format!("{LABEL}.{}", kind.name());
        let mut bytes = [0u8; 128];
        match rustix::fs::fgetxattr(&owner, key, &mut bytes[..]) {
            Ok(length) => Ok(Some(std::str::from_utf8(&bytes[..length])?.to_owned())),
            Err(e) if e.raw_os_error() == libc::ENOATTR => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn mark_service(&self, service: &Service) -> Result<()> {
        let owner = fs::File::open(format!("{}/owner.uid", self.base))?;
        let key = format!("{LABEL}.{}", service.kind.name());
        rustix::fs::fsetxattr(
            &owner,
            key,
            service.identity()?.as_bytes(),
            rustix::fs::XattrFlags::empty(),
        )?;
        Ok(())
    }

    fn service_snapshots(&self, fresh: bool) -> Result<[Snapshot; 2]> {
        let [daemon, agent] = DiskKind::ALL.map(|kind| self.service(kind));
        let [system, gui] = self.query_pair(
            LAUNCH,
            [&["print", &daemon.key()], &["print", &agent.key()]],
        );
        let capture = |service: Service, queried| -> Result<Snapshot> {
            self.check_service_directories(&service)?;
            let state = service.state(self, queried)?;
            let bytes = self.existing_plist(&service)?;
            ensure!(
                !fresh || (state != ServiceState::Loaded && bytes.is_none()),
                "{} {}",
                tr(
                    "拒绝接管已存在的服务。",
                    "Refusing to take over an existing service."
                ),
                service.file
            );
            // 语法破损时要求能从安装归属或 launchd 核实来源。
            // 可解析的未知定义（包括未来格式）绝不按损坏配置接管。
            let definition = match bytes.as_deref() {
                Some(data)
                    if plist::from_bytes::<Value>(data).is_err()
                        && match self.service_marker(service.kind)? {
                            Some(id) => id == service.identity()?,
                            None => state == ServiceState::Loaded,
                        } =>
                {
                    None
                }
                Some(data) => Some(service.identify(data, &self.binary())?),
                None => None,
            };
            Ok(Snapshot {
                service,
                state,
                bytes,
                definition,
                changed_file: false,
                stopped: false,
            })
        };
        let daemon = capture(daemon, system)?;
        let agent = capture(agent, gui)?;
        ensure!(
            ![&daemon, &agent].iter().all(|snapshot| {
                snapshot.state == ServiceState::Loaded || snapshot.bytes.is_some()
            }),
            "{}",
            tr(
                "发现两种后端的服务，请先核实安装状态。",
                "Both backend services are present. Verify the installation before proceeding."
            )
        );
        Ok([daemon, agent])
    }

    fn deployment_record(&self) -> String {
        format!("{}/deployment.plist", self.base)
    }

    pub fn check_deployment(&self) -> Result<()> {
        let path = self.deployment_record();
        if exists(&path)? {
            protected_file(&path)?;
            let record = read(&path, BINARY_LIMIT + 4 * PLIST_LIMIT)
                .ok()
                .and_then(|bytes| plist::from_bytes::<Dictionary>(&bytes).ok());
            let field = |key: &str| record.as_ref()?.get(key);
            let stage = field("Stage").and_then(Value::as_string);
            let stopped = field("Stopped").and_then(Value::as_boolean) == Some(true);
            let detail = match stage {
                Some("preparing-stop") => tr(
                    "已备份。需核实旧盘是否已卸载。",
                    "Backup saved. Verify whether the previous disk was stopped.",
                ),
                Some("stopped") => tr(
                    "旧盘已卸载，原数据已清空。",
                    "Previous disk stopped. Its data was erased.",
                ),
                Some("prepared") => tr(
                    "已备份程序和服务信息。",
                    "Program and service information backed up.",
                ),
                Some("installed") => tr(
                    "新服务已写入，尚未完成清理。",
                    "New service written. Cleanup is pending.",
                ),
                Some("rollback") => tr(
                    "部署失败，回滚未完成。",
                    "Deployment failed. Rollback incomplete.",
                ),
                _ => tr(
                    "请使用 sudo ramdisk status 核实进度。",
                    "Use sudo ramdisk status to verify progress.",
                ),
            };
            let erased = if stopped && stage != Some("stopped") {
                tr(
                    " 旧盘已卸载，原数据已清空。",
                    " Previous disk stopped. Its data was erased.",
                )
            } else {
                ""
            };
            bail!(
                "{} {detail}{erased} {path}",
                tr(
                    "发现未完成的部署，已保留回滚记录。",
                    "Interrupted deployment. Rollback record preserved."
                )
            );
        }
        Ok(())
    }

    fn deployment_backup(
        &self,
        snapshots: &[Snapshot; 2],
        target: DiskKind,
        replacing_binary: bool,
        old_binary: Option<&[u8]>,
    ) -> Dictionary {
        let mut record = Dictionary::new();
        record.insert("Version".into(), 1.into());
        record.insert("Target".into(), target.name().into());
        record.insert("ReplacingProgram".into(), replacing_binary.into());
        if let Some(bytes) = old_binary {
            record.insert("PreviousProgram".into(), Value::Data(bytes.to_vec()));
        }
        for snapshot in snapshots {
            let name = snapshot.service.kind.name();
            let mut previous = Dictionary::new();
            previous.insert(
                "Loaded".into(),
                (snapshot.state == ServiceState::Loaded).into(),
            );
            if let Some(bytes) = &snapshot.bytes {
                previous.insert("Definition".into(), Value::Data(bytes.clone()));
            }
            record.insert(name.into(), Value::Dictionary(previous));
        }
        record
    }

    fn checkpoint(&self, record: &mut Dictionary, stage: &str) -> Result<()> {
        record.insert("Stage".into(), stage.into());
        let mut bytes = Vec::new();
        plist::to_writer_binary(&mut bytes, record)?;
        atomic(&self.deployment_record(), &bytes, 0o600)
    }

    fn check_targets(&self, config: &Config, fresh: bool) -> Result<[Snapshot; 2]> {
        self.check_owner()?;
        self.check_deployment()?;
        let snapshots = self.service_snapshots(fresh)?;
        let binary = self.binary();
        if exists(&binary)? {
            ensure!(
                !fresh,
                "{} {binary}",
                tr(
                    "拒绝接管已存在的系统程序。",
                    "Refusing to take over an existing system program."
                )
            );
            protected_file(&binary)?;
        }
        let user = self.user_state_directory();
        if exists(&user)? {
            self.check_user_directory(&user)?;
        }
        self.service_xml(config)?;
        for snapshot in &snapshots {
            ensure!(
                snapshot.service.kind == config.kind
                    || snapshot.state != ServiceState::Loaded
                    || snapshot.definition.is_some(),
                "{} {}",
                tr(
                    "原服务已加载但其定义缺失。请先恢复原服务，再切换后端。",
                    "The original service is loaded but its definition is missing. Restore it before switching backends."
                ),
                snapshot.service.file
            );
            if snapshot.service.kind == config.kind || snapshot.state == ServiceState::Loaded {
                let known = !fresh
                    && (snapshot.bytes.is_some()
                        || snapshot.state == ServiceState::Loaded
                        || self.service_marker(snapshot.service.kind)?.is_some());
                for path in [snapshot.service.log(), snapshot.service.archive()] {
                    ensure!(
                        known || !exists(&path)?,
                        "{} {path}",
                        tr(
                            "拒绝接管已存在的日志。",
                            "Refusing to take over an existing log."
                        )
                    );
                    self.check_managed_file(snapshot.service.kind, &path)?;
                }
            }
        }
        Ok(snapshots)
    }

    #[cfg(test)]
    pub fn preflight_deploy(&self, config: &Config, fresh: bool) -> Result<()> {
        self.check_targets(config, fresh).map(|_| ())
    }

    pub fn update_program(&self, expected: Option<&(DiskKind, Vec<u8>)>) -> Result<()> {
        self.check_owner()?;
        self.check_deployment()?;
        let binary = self.binary();
        if exists(&binary)? {
            protected_file(&binary)?;
        }
        let bytes = read(env::current_exe()?.canonicalize()?, BINARY_LIMIT)?;
        let snapshots = self.service_snapshots(false)?;
        verify_expected(&snapshots, expected)?;
        atomic(&binary, &bytes, 0o755)
    }

    #[cfg(test)]
    pub fn deploy(&self, config: &Config, install_binary: bool, fresh: bool) -> Result<()> {
        self.deploy_change(
            config,
            install_binary,
            fresh,
            self.raw_service()?.as_ref(),
            None,
            &mut false,
        )
    }

    pub fn deploy_change(
        &self,
        config: &Config,
        install_binary: bool,
        fresh: bool,
        expected: Option<&(DiskKind, Vec<u8>)>,
        rebuild: Option<&LiveDisk>,
        stopped: &mut bool,
    ) -> Result<()> {
        let mut snapshots = self.check_targets(config, fresh)?;
        verify_expected(&snapshots, expected)?;
        let binary_path = self.binary();
        let binary_exists = exists(&binary_path)?;
        ensure!(
            install_binary || binary_exists,
            "{}",
            tr("系统程序缺失。", "The system program is missing.")
        );
        let new_binary = if install_binary {
            Some(read(env::current_exe()?.canonicalize()?, BINARY_LIMIT)?)
        } else {
            None
        };
        let target = usize::from(config.kind == DiskKind::Apfs);
        let service = &snapshots[target].service;
        let desired = service.definition(&binary_path, config);
        let same_definition = snapshots[target].definition.as_ref() == Some(&desired);
        if same_definition
            && binary_exists
            && let Some(bytes) = &new_binary
        {
            atomic(&binary_path, bytes, 0o755)?;
            return Ok(());
        }
        // 已加载的服务若仅丢失定义，保留其当前注册并补写下次读取的定义。
        let retain_registration = snapshots[target].state == ServiceState::Loaded
            && snapshots[target].definition.is_none();
        let register = snapshots[target].state != ServiceState::Offline
            && !retain_registration
            && !(same_definition && snapshots[target].state == ServiceState::Loaded)
            && self.disabled(service)? == Some(false);
        if same_definition && !register && rebuild.is_none() {
            if let Some(bytes) = new_binary {
                atomic(&binary_path, &bytes, 0o755)?;
            }
            return Ok(());
        }

        let final_xml = xml(&desired)?;
        let guarded = snapshots[target].guarded_definition(&desired)?;
        let old_binary = if install_binary && binary_exists {
            Some(read(&binary_path, BINARY_LIMIT)?)
        } else {
            None
        };
        self.ensure_user_state_directory()?;
        if config.kind == DiskKind::Apfs {
            self.create_dirs(&self.home, "Library/LaunchAgents")?;
            self.create_dirs(&self.home, "Library/Logs")?;
        }

        let mut record = self.deployment_backup(
            &snapshots,
            config.kind,
            install_binary,
            old_binary.as_deref(),
        );
        for snapshot in &snapshots {
            self.ensure_unmodified(snapshot)?;
        }
        if let Some(LiveDisk { kind, state }) = rebuild {
            record.insert("PreviousDisk".into(), state.backup(*kind)?);
            self.checkpoint(&mut record, "preparing-stop")?;
            if let Err(error) = self.stop(*kind, state) {
                self.remove(RunAs::Current, &self.deployment_record())?;
                return Err(error);
            }
            *stopped = true;
            record.insert("Stopped".into(), true.into());
            self.checkpoint(&mut record, "stopped")?;
            if same_definition && !register {
                return self.remove(RunAs::Current, &self.deployment_record());
            }
        } else {
            self.checkpoint(&mut record, "prepared")?;
        }
        let mut binary_changed = false;
        let mut bootstrap_attempted = false;
        let result = (|| -> Result<()> {
            if let Some(bytes) = &new_binary {
                atomic(&binary_path, bytes, 0o755)?;
                binary_changed = true;
            }
            for snapshot in &mut snapshots {
                self.ensure_unmodified(snapshot)?;
                if snapshot.state == ServiceState::Loaded
                    && !(retain_registration && snapshot.service.kind == config.kind)
                {
                    snapshot.stopped = self.bootout(&snapshot.service)? == ServiceState::Missing;
                }
                if snapshot.service.kind != config.kind && snapshot.bytes.is_some() {
                    self.ensure_unmodified(snapshot)?;
                    snapshot.changed_file = true;
                    self.remove(snapshot.service.kind.run_as(), &snapshot.service.file)?;
                }
            }
            let snapshot = &mut snapshots[target];
            self.ensure_unmodified(snapshot)?;
            snapshot.changed_file = true;
            if register {
                // launchd 保留本次读到的定义。磁盘上的最终定义供开机或下次登录载入。
                self.write(
                    config.kind.run_as(),
                    &snapshot.service.file,
                    &guarded,
                    0o644,
                )?;
                bootstrap_attempted = true;
                self.bootstrap(&snapshot.service)?;
                ensure!(
                    self.existing_plist(&snapshot.service)?.as_ref() == Some(&guarded),
                    "{} {}",
                    tr(
                        "服务文件在注册期间发生变化。",
                        "The service file changed during registration."
                    ),
                    snapshot.service.file
                );
            }
            self.write(
                config.kind.run_as(),
                &snapshot.service.file,
                &final_xml,
                0o644,
            )?;
            self.ensure_definition(&snapshot.service, &final_xml)?;
            self.mark_service(&snapshot.service)?;
            self.checkpoint(&mut record, "installed")
        })();

        if let Err(error) = result {
            let _ = self.checkpoint(&mut record, "rollback");
            let new_service = &snapshots[target].service;
            let remove_new_service = || -> Result<()> {
                if bootstrap_attempted && self.service_state(new_service)? == ServiceState::Loaded {
                    self.bootout(new_service)?;
                }
                Ok(())
            };
            let removal = remove_new_service();
            let reload_previous = removal.is_ok();
            let mut rollback = Vec::new();
            let mut restore = |result: Result<()>| {
                if let Err(e) = result {
                    rollback.push(format!("{e:#}"));
                }
            };
            restore(removal);
            for (index, snapshot) in snapshots.iter().enumerate() {
                let restored = self.restore_service(
                    snapshot,
                    (index == target).then_some([&guarded, &final_xml]),
                    reload_previous,
                );
                restore(restored.and_then(|_| {
                    if (snapshot.changed_file || snapshot.stopped) && snapshot.bytes.is_some() {
                        self.ensure_unmodified(snapshot)?;
                        self.mark_service(&snapshot.service)?;
                    }
                    Ok(())
                }));
            }
            if binary_changed {
                restore(match old_binary {
                    Some(bytes) => atomic(&binary_path, &bytes, 0o755),
                    None => self.remove(RunAs::Current, &binary_path),
                });
            }
            if rollback.is_empty()
                && let Err(error) = self.remove(RunAs::Current, &self.deployment_record())
            {
                rollback.push(format!("{error:#}"));
            }
            if !rollback.is_empty() {
                bail!(
                    "{error:#}\n{} {}",
                    tr(
                        "部署回滚未完成，已保留回滚记录。",
                        "Deployment rollback was incomplete. The rollback record was preserved."
                    ),
                    rollback.join("\n")
                );
            }
            return Err(error.context(tr(
                "部署失败，已恢复原程序和服务定义。",
                "Deployment failed. The previous program and service definitions were restored.",
            )));
        }
        self.remove(RunAs::Current, &self.deployment_record())?;
        Ok(())
    }

    fn ensure_definition(&self, service: &Service, expected: &[u8]) -> Result<()> {
        ensure!(
            self.existing_plist(service)?.as_deref() == Some(expected),
            tr(
                "服务定义在写入后发生变化。",
                "The service definition changed after writing."
            )
        );
        Ok(())
    }

    fn ensure_unmodified(&self, snapshot: &Snapshot) -> Result<()> {
        ensure!(
            self.existing_plist(&snapshot.service)? == snapshot.bytes,
            "{} {}",
            tr(
                "服务文件在部署期间发生变化。",
                "The service file changed during deployment."
            ),
            snapshot.service.file
        );
        Ok(())
    }

    fn restore_service(
        &self,
        snapshot: &Snapshot,
        staged: Option<[&Vec<u8>; 2]>,
        reload: bool,
    ) -> Result<()> {
        if !snapshot.changed_file && !snapshot.stopped {
            return Ok(());
        }
        let service = &snapshot.service;
        let run_as = service.kind.run_as();
        let current = self.existing_plist(service)?;
        ensure!(
            current == snapshot.bytes
                || (snapshot.changed_file
                    && (current.is_none()
                        || staged.is_some_and(|staged| staged
                            .into_iter()
                            .any(|bytes| current.as_ref() == Some(bytes))))),
            "{} {}",
            tr(
                "服务文件在回滚期间发生变化。",
                "The service file changed during rollback."
            ),
            service.file
        );
        if reload
            && snapshot.stopped
            && self.service_state(service)? == ServiceState::Missing
            && self.disabled(service)? == Some(false)
        {
            let definition = snapshot.definition.as_ref().context(tr(
                "缺少原服务定义，无法恢复加载状态。",
                "The original service definition is missing. Its load state could not be restored.",
            ))?;
            let guarded = snapshot.guarded_definition(definition)?;
            self.write(run_as, &service.file, &guarded, 0o644)?;
            let registered = self.bootstrap(service);
            // 恢复原定义，即使 launchctl 报错也保留原文件。
            self.write(
                run_as,
                &service.file,
                snapshot.bytes.as_ref().unwrap(),
                0o644,
            )?;
            return registered.map(|_| ());
        }
        if snapshot.changed_file && current != snapshot.bytes {
            if let Some(bytes) = &snapshot.bytes {
                self.write(run_as, &service.file, bytes, 0o644)?;
            } else {
                self.remove(run_as, &service.file)?;
            }
        }
        Ok(())
    }

    fn check_managed_file(&self, kind: DiskKind, path: &str) -> Result<()> {
        if !exists(path)? {
            return Ok(());
        }
        match kind {
            DiskKind::Tmpfs => protected_file(path),
            DiskKind::Apfs => {
                let info = fs::symlink_metadata(path)?;
                ensure!(
                    info.is_file()
                        && info.uid() == self.uid
                        && info.nlink() == 1
                        && info.mode() & 0o022 == 0,
                    "{} {path}",
                    tr(
                        "受管文件的类型、归属或权限不安全。",
                        "Unsafe managed file type, owner, or permissions."
                    )
                );
                Ok(())
            }
        }
    }

    fn check_directory_contents(&self, path: &str, known: &[&str]) -> Result<()> {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            ensure!(
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| known.contains(&name)),
                "{} {}",
                tr(
                    "发现未知文件，已停止卸载。",
                    "Uninstallation stopped because an unknown file was found."
                ),
                entry.path().display()
            );
        }
        Ok(())
    }

    fn removal_files(&self, snapshot: &Snapshot) -> Result<Vec<String>> {
        let service = &snapshot.service;
        let mut paths = vec![self.state_path(service.kind)];
        if snapshot.bytes.is_some()
            || snapshot.state == ServiceState::Loaded
            || self.service_marker(service.kind)?.is_some()
        {
            paths.extend([service.log(), service.archive()]);
        }
        Ok(paths)
    }

    fn check_removal(&self) -> Result<[Snapshot; 2]> {
        self.check_owner()?;
        self.check_deployment()?;
        self.check_directory_contents(
            &self.base,
            &["owner.uid", "ramdisk", "tmpfs.state.plist", "user"],
        )?;
        let user = self.user_state_directory();
        if exists(&user)? {
            self.check_user_directory(&user)?;
            self.check_directory_contents(&user, &["apfs.state.plist"])?;
        }
        self.check_managed_file(DiskKind::Tmpfs, &self.binary())?;
        let snapshots = self.service_snapshots(false)?;
        for snapshot in &snapshots {
            let service = &snapshot.service;
            for path in self.removal_files(snapshot)? {
                self.check_managed_file(service.kind, &path)?;
            }
        }
        Ok(snapshots)
    }

    pub fn preflight_uninstall(&self) -> Result<()> {
        self.check_removal()?;
        Ok(())
    }

    pub fn remove_installation(&self) -> Result<()> {
        let snapshots = self.check_removal()?;
        for snapshot in &snapshots {
            if snapshot.state == ServiceState::Loaded {
                self.bootout(&snapshot.service)?;
            }
        }
        for snapshot in &snapshots {
            let service = &snapshot.service;
            let run_as = service.kind.run_as();
            for path in self.removal_files(snapshot)? {
                self.check_managed_file(service.kind, &path)?;
                self.remove(run_as, &path)?;
            }
            self.ensure_unmodified(snapshot)?;
            self.remove(run_as, &service.file)?;
        }
        let user = self.user_state_directory();
        if exists(&user)? {
            fs::remove_dir(user)?;
        }
        self.remove(RunAs::Current, &self.binary())?;
        self.remove(RunAs::Current, &format!("{}/owner.uid", self.base))?;
        fs::remove_dir(&self.base)?;
        Ok(())
    }
}
