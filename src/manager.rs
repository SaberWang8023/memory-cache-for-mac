use crate::{
    config::{Config, Level},
    disk::{DiskKind, LiveDisk, State},
    i18n::tr,
    system::App,
    ui,
};
use anyhow::{Context, Result, bail, ensure};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    Start,
    Stop,
    Restart,
    Status,
}

pub struct Request {
    pub action: Action,
    pub yes: bool,
    pub non_interactive: bool,
}

#[derive(Debug, PartialEq)]
pub enum ManageOutcome {
    Done,
    NeedsAdmin,
}

enum Operation<'a> {
    Keep(Option<&'a State>),
    Stop(DiskKind, &'a State),
    Resume(DiskKind, &'a State),
    Create(&'a Config, Option<&'a State>),
}

impl Operation<'_> {
    fn kind(&self) -> Option<DiskKind> {
        match self {
            Self::Keep(_) => None,
            Self::Stop(kind, _) | Self::Resume(kind, _) => Some(*kind),
            Self::Create(config, _) => Some(config.kind),
        }
    }

    fn stopping(&self) -> Option<&State> {
        match self {
            Self::Stop(_, state) => Some(state),
            Self::Create(_, current) => *current,
            _ => None,
        }
    }

    fn execute(self, app: &App, boot: &str, auto: bool) -> Result<()> {
        match self {
            Self::Keep(Some(state)) if !auto => {
                println!(
                    "{} {}",
                    tr("盘已在运行", "Disk already running at"),
                    state.path
                );
            }
            Self::Keep(None) if !auto => println!("{}", tr("盘已停止。", "Disk is stopped.")),
            Self::Keep(_) => {}
            Self::Stop(kind, state) => {
                app.stop(kind, state)?;
                println!("{} {}", tr("已停止", "Stopped"), state.target());
            }
            Self::Resume(kind, state) => {
                app.finish(kind, state)?;
                if auto {
                    app.log(
                        Level::Info,
                        format_args!("Disk initialization completed at {}", state.path),
                    );
                } else {
                    println!(
                        "{} {}",
                        tr("已完成盘的初始化", "Disk initialization completed at"),
                        state.path
                    );
                }
            }
            Self::Create(config, current) => {
                if let Some(state) = current {
                    app.stop(config.kind, state)?;
                }
                let started = app
                    .create(config.kind, &config.disk, boot)
                    .and_then(|state| app.finish(config.kind, &state));
                if current.is_some() {
                    started.with_context(|| {
                        tr(
                            "原盘已卸载，盘内数据已清空。重新创建失败。",
                            "The old disk was unmounted and its data was erased. Recreation failed.",
                        )
                    })?;
                } else {
                    started?;
                }
                if auto {
                    app.log(
                        Level::Info,
                        format_args!("Started {} ({} MiB)", config.disk.path, config.disk.mib),
                    );
                } else {
                    println!(
                        "{} {} ({} MiB)",
                        tr("已启动", "Started"),
                        config.disk.path,
                        config.disk.mib
                    );
                }
            }
        }
        Ok(())
    }
}

impl App {
    pub fn auto_start(&mut self, registered: &Config) -> Result<()> {
        let _lock = self.lock()?;
        ensure!(
            self.admin == (registered.kind == DiskKind::Tmpfs),
            "Unexpected launchd identity"
        );
        self.level = registered.level;
        let outcome = self.run_registered(registered);
        if let Err(error) = &outcome {
            self.log(Level::Error, format_args!("{error:#}"));
        }
        if let Err(error) = self.rotate_log(registered.kind) {
            self.log(
                Level::Warn,
                format_args!("Cannot rotate the service log: {error:#}"),
            );
        }
        outcome.map_err(|_| crate::cli::Reported.into())
    }

    fn run_registered(&self, registered: &Config) -> Result<()> {
        self.check_deployment()?;
        let config = self.load()?;
        // 旧 launchd 请求可能在配置提交前已排队。整个比对和创建必须使用同一把锁。
        if !config.disk.auto_start || &config != registered {
            return Ok(());
        }
        let boot = self.boot_session()?;
        let live = self.live(&boot)?;
        let operation = self.plan_operation(Action::Start, Some(&config), live.as_ref())?;
        self.timed("automatic startup", || operation.execute(self, &boot, true))
    }

    pub fn manage(&mut self, request: Request) -> Result<ManageOutcome> {
        let started = Instant::now();
        if request.action == Action::Status {
            let _lock = self.status_lock()?;
            self.status(&self.load())?;
            return Ok(ManageOutcome::Done);
        }

        let mut approved = None;
        loop {
            let lock = self.lock()?;
            let locked = Instant::now();
            // 停盘只依赖运行记录，允许在服务配置损坏或丢失时执行。
            let config = if request.action == Action::Stop {
                self.load().ok()
            } else {
                self.check_deployment()?;
                Some(self.load()?)
            };
            if let Some(config) = &config {
                self.level = config.level;
            }
            self.log_elapsed("lock", locked - started);
            self.log_elapsed("configuration", locked.elapsed());

            let boot = self.boot_session()?;
            let live = self.live(&boot)?;
            if let Some((old_config, old_live)) = &approved {
                ensure!(
                    old_live == &live && (request.action == Action::Stop || old_config == &config),
                    "{}",
                    tr(
                        "确认期间盘或配置发生变化。请重新执行命令。",
                        "The disk or configuration changed during confirmation. Run the command again."
                    )
                );
            }
            let operation = self.plan_operation(request.action, config.as_ref(), live.as_ref())?;

            let confirmation = if !request.yes && approved.is_none() {
                operation.stopping()
            } else {
                None
            };
            if confirmation.is_some() {
                ensure!(
                    !request.non_interactive && ui::terminal(),
                    "{}",
                    tr(
                        "此操作会清空盘内数据。请在终端确认，或显式传入 --yes。",
                        "This operation erases disk data. Confirm in a terminal or explicitly pass --yes."
                    )
                );
            }
            if !self.admin && operation.kind() == Some(DiskKind::Tmpfs) {
                // 提权后的进程在锁内重新检查，数据丢失确认只做一次。
                return Ok(ManageOutcome::NeedsAdmin);
            }
            if let Some(state) = confirmation {
                let path = state.target().to_owned();
                drop(lock);
                let warning = tr(
                    "卸载将永久清空盘内数据",
                    "Unmounting will erase all disk data",
                );
                ui::require_confirmation(&format!("{warning} ({path})"))?;
                approved = Some((config, live));
                continue;
            }

            self.timed("disk operation", || operation.execute(self, &boot, false))?;
            return Ok(ManageOutcome::Done);
        }
    }

    fn plan_operation<'a>(
        &self,
        action: Action,
        config: Option<&'a Config>,
        live: Option<&'a LiveDisk>,
    ) -> Result<Operation<'a>> {
        if action == Action::Stop {
            return Ok(match live {
                Some(LiveDisk { kind, state }) => Operation::Stop(*kind, state),
                None => Operation::Keep(None),
            });
        }
        let config = config.context("Missing disk configuration")?;
        let current = if let Some(LiveDisk { kind, state }) = live {
            if let Some(device) = state.interrupted_device() {
                bail!(
                    "{} {device}",
                    tr(
                        "APFS 创建中断。请运行 ramdisk stop 安全清理设备",
                        "APFS creation was interrupted. Run 'ramdisk stop' to safely clean up"
                    )
                );
            }
            ensure!(
                *kind == config.kind,
                "{}",
                tr(
                    "运行盘和配置使用不同后端。请先运行 ramdisk stop，再检查配置。",
                    "The running disk and configuration use different backends. Run 'ramdisk stop' and verify the configuration."
                )
            );
            if action != Action::Restart {
                return Ok(if state.needs_initialization() {
                    Operation::Resume(*kind, state)
                } else {
                    Operation::Keep(Some(state))
                });
            }
            Some(state)
        } else {
            None
        };

        let path = &config.disk.path;
        if current.is_none_or(|state| &state.path != path) {
            self.check_mount(config.kind, path)?;
            if let Some(state) = current {
                state.check_new_mount_path(path)?;
            }
            self.available(path)?;
        }
        Ok(Operation::Create(config, current))
    }
}
