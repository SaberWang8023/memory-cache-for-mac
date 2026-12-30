//! 向导和 sudo 之间只传递参数及快照摘要。真正写入之前重新读取磁盘与安装状态。
use crate::{
    args::{Options, UsageError},
    config::{Config, FutureSchema},
    disk::{DiskKind, LiveDisk},
    i18n::tr,
    system::{self, App, VERSION, atomic, exists, protected_dir, protected_file},
    ui,
};
use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{env, fs, os::unix::fs::DirBuilderExt};

#[derive(Debug)]
struct Snapshot {
    fresh: bool,
    version: Option<Version>,
    config: Option<Config>,
    service: Option<(DiskKind, Vec<u8>)>,
    live: Option<LiveDisk>,
    boot: String,
    digest: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    expected: String,
    arguments: Vec<String>,
    auto_start: bool,
    rebuild: bool,
}

impl Proposal {
    fn new(snapshot: &Snapshot, config: &Config, rebuild: bool) -> Self {
        Self {
            expected: snapshot.digest.clone(),
            arguments: config.arguments(),
            auto_start: config.disk.auto_start,
            rebuild,
        }
    }
}

impl Snapshot {
    fn upgrade(&self) -> bool {
        !self.fresh
            && self
                .version
                .as_ref()
                .is_none_or(|v| v.to_string() != VERSION)
    }

    fn needs_rebuild(&self, cfg: &Config) -> bool {
        self.live.as_ref().is_some_and(|LiveDisk { kind, state }| {
            *kind != cfg.kind || state.path != cfg.disk.path || state.mib != cfg.disk.mib
        })
    }

    fn require_switch(&self, cfg: &Config) -> bool {
        self.live.as_ref().is_some_and(|live| live.kind != cfg.kind)
    }
}

impl App {
    pub fn reject_legacy(&self) -> Result<()> {
        for name in [
            "config.toml",
            "config.toml.bak",
            "config.toml.invalid",
            "version",
            "tmpfs.toml",
            "user/apfs.toml",
        ] {
            ensure!(
                !exists(&format!("{}/{name}", self.base))?,
                tr(
                    "检测到 v1 安装。请先保存数据，使用 v1 执行 stop 和 uninstall --purge，再运行 ramdisk init。",
                    "Found a v1 installation. Back up your data and use v1 stop and uninstall --purge before ramdisk init."
                )
            );
        }
        Ok(())
    }

    fn installed_version(&self) -> Result<Option<Version>> {
        let path = self.binary();
        if !exists(&path)? {
            return Ok(None);
        }
        protected_file(&path)?;
        let version = self.run(system::RunAs::Current, &path, &["--version"])?;
        let installed = Version::parse(
            version
                .strip_prefix("ramdisk ")
                .context(tr("系统程序版本格式无效", "Invalid installed version"))?,
        )?;
        ensure!(
            installed.major >= 2,
            tr(
                "请先清理 v1 安装",
                "Remove the v1 installation before continuing"
            )
        );
        ensure!(
            installed <= Version::parse(VERSION)?,
            "{} {installed}",
            tr(
                "禁止降级，请使用已安装版本或更新的命令",
                "Downgrade refused. Use the installed version or newer:"
            )
        );
        Ok(Some(installed))
    }

    // 调用方在已有目录上持锁；首次打开向导时不创建任何目录或服务。
    fn init_snapshot(&self) -> Result<Snapshot> {
        let owner = format!("{}/owner.uid", self.base);
        let fresh = !exists(&owner)?;
        let boot = self.boot_session()?;
        let mut hash = Sha256::new();
        hash.update(format!("{}:{boot}:{fresh}", self.uid));
        if exists(&self.base)? {
            protected_dir(&self.base)?;
            self.reject_legacy()?;
            self.check_deployment()?;
            if fresh {
                ensure!(
                    fs::read_dir(&self.base)?.next().is_none(),
                    tr(
                        "安装目录包含未知文件",
                        "Installation directory is not empty"
                    )
                );
            } else {
                protected_file(&owner)?;
                ensure!(
                    fs::read_to_string(owner)?.trim() == self.uid.to_string(),
                    "Installation owner changed"
                );
            }
        }
        let version = self.installed_version()?;
        let live = if fresh { None } else { self.live(&boot)? };
        hash.update(format!("{version:?}/{live:?}"));
        let service = self.raw_service()?;
        let config = match &service {
            Some((kind, bytes)) => {
                ensure!(
                    !fresh,
                    tr(
                        "已有同名服务，拒绝接管",
                        "Refusing to take over an existing service"
                    )
                );
                hash.update(kind.name());
                hash.update(bytes);
                match self.parse_service(*kind, bytes) {
                    Ok(config) => Some(config),
                    Err(error) if error.is::<FutureSchema>() => return Err(error),
                    Err(error) => {
                        eprintln!(
                            "{}: {error:#}",
                            tr("配置读取失败", "Cannot read configuration")
                        );
                        None
                    }
                }
            }
            None => None,
        };
        Ok(Snapshot {
            fresh,
            service,
            version,
            config,
            live,
            boot,
            digest: format!("{:x}", hash.finalize()),
        })
    }

    fn initial_config(&self, snapshot: &Snapshot, interactive: bool) -> Result<Option<Config>> {
        if let Some(config) = &snapshot.config {
            return Ok(Some(config.clone()));
        }
        let default_kind = if self.tmpfs {
            DiskKind::Tmpfs
        } else {
            DiskKind::Apfs
        };
        if snapshot.fresh {
            return Ok(Some(self.defaults(default_kind)?));
        }
        ensure!(
            interactive,
            tr(
                "配置缺失或损坏，请交互执行 ramdisk init",
                "Damaged or missing configuration. Run ramdisk init interactively."
            )
        );
        let mut config = if let Some(LiveDisk { kind, state }) = &snapshot.live {
            let mut cfg = self.defaults(*kind)?;
            cfg.disk.path = state.path.clone();
            cfg.disk.size = format!("{}M", state.mib);
            eprintln!(
                "{}  {}  {} MiB  {}",
                tr("已核实当前盘", "Verified running disk"),
                kind.name(),
                state.mib,
                state.path
            );
            cfg
        } else {
            let kind = if let Some((kind, _)) = &snapshot.service {
                *kind
            } else if self.service_loaded(DiskKind::Apfs)? {
                DiskKind::Apfs
            } else {
                default_kind
            };
            self.defaults(kind)?
        };
        self.validate(&mut config)?;
        let recover = ui::approve(tr(
            "配置缺失或损坏。恢复可核实的位置和容量，其余项使用默认值，继续？",
            "Configuration missing or damaged. Recover verified path and size, use defaults for unknown settings and continue?",
        ))?;
        Ok(recover.then_some(config))
    }

    fn plan(&self, snapshot: &Snapshot, opts: &Options) -> Result<Option<Proposal>> {
        let upgrade = snapshot.upgrade();
        if upgrade && (opts.changes() || opts.apply || opts.yes) {
            bail!(tr(
                "请先单独执行 ramdisk init 更新系统副本，再修改配置",
                "Run ramdisk init alone to update before editing settings."
            ));
        }
        if upgrade {
            return Ok(Some(Proposal {
                expected: snapshot.digest.clone(),
                arguments: Vec::new(),
                auto_start: false,
                rebuild: false,
            }));
        }
        let Some(base) = self.initial_config(snapshot, !opts.non_interactive)? else {
            return Ok(None);
        };
        let fresh = snapshot.fresh;
        let mut config = if opts.non_interactive {
            opts.merge(self, &base)?
        } else {
            let Some(cfg) = ui::edit(self, &base, fresh, snapshot.live.is_some())? else {
                return Ok(None);
            };
            cfg
        };
        self.validate(&mut config)?;
        let changed = Some(&config) != snapshot.config.as_ref();
        if !changed
            && !(opts.apply && snapshot.needs_rebuild(&config))
            && self.service_loaded(config.kind)?
        {
            println!("{}", tr("配置未改变", "Configuration unchanged"));
            return Ok(None);
        }
        let rebuild = if opts.non_interactive {
            ensure!(
                !snapshot.require_switch(&config) || opts.apply,
                tr(
                    "切换运行中的盘需要 --apply --yes",
                    "Switching a running disk requires --apply --yes"
                )
            );
            let rebuild = opts.apply && snapshot.needs_rebuild(&config);
            ensure!(
                !rebuild || opts.yes,
                tr(
                    "重建会清空盘内数据，请提供 --apply --yes",
                    "Rebuilding erases data. Supply --apply --yes."
                )
            );
            rebuild
        } else {
            let live = snapshot.live.as_ref();
            let Some(apply) = ui::confirm(snapshot.config.as_ref(), &config, live, fresh)? else {
                return Ok(None);
            };
            apply && snapshot.needs_rebuild(&config)
        };
        Ok(Some(Proposal::new(snapshot, &config, rebuild)))
    }

    fn apply_proposal(&mut self, snapshot: &Snapshot, proposal: &Proposal) -> Result<()> {
        ensure!(self.admin, "Administrative access required");
        ensure!(
            proposal.expected == snapshot.digest,
            tr(
                "配置、程序或挂载状态已变化，请重新执行 ramdisk init",
                "The configuration, installation or mount changed. Run ramdisk init again."
            )
        );
        if snapshot.upgrade() {
            ensure!(
                proposal.arguments.is_empty() && !proposal.rebuild && !proposal.auto_start,
                tr(
                    "升级不能同时修改配置",
                    "Upgrade cannot change disk settings"
                )
            );
            self.update_program(snapshot.service.as_ref())?;
            println!(
                "{} {VERSION}",
                tr(
                    "已更新系统副本，保留挂载状态",
                    "Updated system copy without changing the mount:"
                )
            );
            if snapshot.config.is_none() {
                eprintln!(
                    "{}",
                    tr(
                        "请再次交互执行 ramdisk init 修复配置。",
                        "Run ramdisk init again interactively to repair the configuration."
                    )
                );
            }
            return Ok(());
        }
        let args: Vec<_> = proposal.arguments.iter().map(String::as_str).collect();
        let cfg = self.parse_arguments(&args, proposal.auto_start)?;
        let rebuild = proposal.rebuild && snapshot.needs_rebuild(&cfg);
        ensure!(
            !snapshot.require_switch(&cfg) || rebuild,
            tr("切换后端不能延迟应用", "Cannot defer a backend switch")
        );
        let disk = &cfg.disk;
        self.level = cfg.level;
        self.check_mount(cfg.kind, &disk.path)?;
        if snapshot
            .live
            .as_ref()
            .is_none_or(|live| live.state.path != disk.path)
        {
            if let Some(LiveDisk { state, .. }) = &snapshot.live {
                state.check_new_mount_path(&disk.path)?;
            }
            self.available(&disk.path)?;
        }
        let owner = format!("{}/owner.uid", self.base);
        if snapshot.fresh {
            atomic(&owner, self.uid.to_string().as_bytes(), 0o644)?;
        }
        let mut stopped = false;
        let deployment = self.deploy_change(
            &cfg,
            snapshot.fresh,
            snapshot.fresh,
            snapshot.service.as_ref(),
            snapshot.live.as_ref().filter(|_| rebuild),
            &mut stopped,
        );
        if let Err(error) = deployment {
            if snapshot.fresh
                && self.check_deployment().is_ok()
                && !exists(&self.binary())?
                && self.raw_service()?.is_none()
            {
                fs::remove_file(&owner)?;
                let _ = fs::remove_dir(format!("{}/user", self.base));
            }
            if stopped {
                // 仅在服务已成功回滚且原参数可核实时尝试恢复一个空盘。
                if let Some(LiveDisk { kind, state }) = &snapshot.live
                    && let Some(previous) = &snapshot.config
                    && previous.kind == *kind
                    && self.check_deployment().is_ok()
                    && self.load().ok().as_ref() == Some(previous)
                    && self.live(&snapshot.boot)?.is_none()
                {
                    let mut old = previous.disk.clone();
                    old.path = state.path.clone();
                    old.mib = state.mib;
                    if let Err(e) = self
                        .create(*kind, &old, &snapshot.boot)
                        .and_then(|s| self.finish(*kind, &s))
                    {
                        eprintln!(
                            "{}: {e:#}",
                            tr("旧盘恢复失败", "Could not recreate the previous disk")
                        );
                    }
                }
                return Err(error.context(tr(
                    "旧盘已卸载，原有数据无法恢复",
                    "The previous disk was unmounted. Its data cannot be recovered.",
                )));
            }
            return Err(error);
        }
        if snapshot.fresh || rebuild {
            self.create(cfg.kind, disk, &snapshot.boot)
                .and_then(|state| self.finish(cfg.kind, &state))
                .context(tr(
                    "配置已保存，建盘或初始化失败。请运行 ramdisk status",
                    "Configuration saved. Disk creation or initialization failed. Run ramdisk status.",
                ))?;
            println!("{} {}", tr("已挂载至", "Mounted at"), disk.path);
        } else {
            if let Some(LiveDisk { kind, state }) = &snapshot.live
                && !state.needs_initialization()
                && state.interrupted_device().is_none()
            {
                let added: Vec<_> = disk
                    .directories
                    .iter()
                    .filter(|p| {
                        snapshot
                            .config
                            .as_ref()
                            .is_none_or(|c| !c.disk.directories.contains(p))
                    })
                    .cloned()
                    .collect();
                if !added.is_empty() {
                    ensure!(
                        self.current(*kind, &snapshot.boot)?.as_ref() == Some(state),
                        "Mount changed"
                    );
                    self.prepare_directories(&state.path, &added, false)
                        .context(tr(
                            "设置已保存，但创建新增目录失败",
                            "Settings saved but new directories could not be created",
                        ))?;
                }
            }
            println!(
                "{}",
                tr(
                    "已保存设置，保留当前挂载状态",
                    "Settings saved. Mount unchanged."
                )
            );
        }
        Ok(())
    }
}

pub fn run(options: &Options) -> Result<()> {
    if !options.non_interactive && !ui::terminal() {
        return Err(UsageError::new(tr(
            "无交互终端，请使用 ramdisk init --non-interactive",
            "No terminal. Use ramdisk init --non-interactive.",
        ))
        .into());
    }
    let app = App::for_setup()?;
    let snapshot = {
        let _lock = exists(&app.base)?.then(|| app.status_lock()).transpose()?;
        app.init_snapshot()?
    };
    let Some(proposal) = app.plan(&snapshot, options)? else {
        return Ok(());
    };
    let mut bytes = Vec::new();
    plist::to_writer_binary(&mut bytes, &proposal)?;
    if app.admin {
        return commit(&bytes);
    }
    let exe = env::current_exe()?.canonicalize()?;
    system::elevate(
        exe.to_str().context("Invalid executable path")?,
        &["_commit"],
        Some(&bytes),
        options.non_interactive,
    )
}

pub fn commit(bytes: &[u8]) -> Result<()> {
    let mut app = App::for_setup()?;
    ensure!(app.admin, "Administrative access required");
    let proposal: Proposal = plist::from_bytes(bytes)?;
    if !exists(&app.base)? {
        fs::DirBuilder::new().mode(0o755).create(&app.base)?;
        fs::set_permissions(
            &app.base,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )?;
    }
    let _lock = app.lock()?;
    let current = app.init_snapshot()?;
    app.apply_proposal(&current, &proposal)
}

pub fn uninstall(app: &App, yes: bool, non_interactive: bool) -> Result<()> {
    ensure!(app.admin, "Administrative access required");
    ensure!(
        yes || !non_interactive,
        tr("卸载需要 --yes 确认", "Uninstall requires --yes")
    );
    let boot = app.boot_session()?;
    let (original, original_service) = {
        let _lock = app.status_lock()?;
        app.check_deployment()?;
        app.preflight_uninstall()?;
        let live = app.live(&boot)?;
        ensure!(
            live.is_some() || app.load().is_ok(),
            tr(
                "缺少可验证的配置和运行记录。请先运行 ramdisk init 修复配置再卸载。",
                "Neither the configuration nor a running disk could be verified. Run ramdisk init to repair settings before uninstalling."
            )
        );
        (live, app.raw_service()?)
    };
    if !yes {
        let path = original.as_ref().map_or("", |live| live.state.target());
        ui::require_confirmation(&format!(
            "{} {path}",
            tr(
                "卸载将删除服务、配置、日志，并清空运行盘内全部数据。",
                "Uninstall removes services, settings, logs and ALL data on the mounted RAM disk."
            )
        ))?;
    }
    let _lock = app.lock()?;
    app.preflight_uninstall()?;
    ensure!(
        app.live(&boot)? == original && app.raw_service()? == original_service,
        tr(
            "配置或挂载状态已变化，卸载已取消",
            "Configuration or mount changed. Uninstall canceled."
        )
    );
    if let Some(LiveDisk { kind, state }) = original {
        app.stop(kind, &state)?;
    }
    app.remove_installation()?;
    println!("{}", tr("已卸载 Ramdisk", "Ramdisk uninstalled"));
    Ok(())
}

#[cfg(test)]
mod tests;
