use crate::{
    config::{Config, Disk, Level, capacity},
    disk::{DiskKind, State},
    system::{App, confirm},
};
use anyhow::{Context, Result, bail, ensure};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    Start,
    Stop,
    Restart,
    Status,
    Auto,
}

pub struct Request {
    pub action: Action,
    pub target: Option<DiskKind>,
    pub yes: bool,
}

#[derive(Debug, PartialEq)]
pub enum ManageOutcome {
    Done,
    NeedsAdmin,
}

enum DiskAction<'a> {
    Keep,
    Stop(State),
    Start(&'a Disk),
    Restart(State, &'a Disk),
    Resume(State, &'a Disk),
}

impl DiskAction<'_> {
    fn stopping(&self) -> Option<&State> {
        match self {
            Self::Stop(state) | Self::Restart(state, _) => Some(state),
            _ => None,
        }
    }

    fn creating(&self) -> Option<&Disk> {
        match self {
            Self::Start(disk) | Self::Restart(_, disk) => Some(disk),
            _ => None,
        }
    }

    fn change_mib(&self) -> i64 {
        let added = self.creating().map_or(0, |disk| disk.mib);
        let removed = self.stopping().map_or(0, |state| state.mib);
        added as i64 - removed as i64
    }
}

struct DiskPlan<'a> {
    kind: DiskKind,
    action: DiskAction<'a>,
}

#[derive(Default)]
struct Plan<'a> {
    steps: Vec<DiskPlan<'a>>,
    live_mib: u64,
    limit_mib: u64,
    failed: bool,
}

impl<'a> Plan<'a> {
    fn for_stop(app: &App, target: Option<DiskKind>, boot: &str) -> Result<Self> {
        let mut plan = Self::default();
        for kind in DiskKind::ALL {
            if target.is_some_and(|selected| selected != kind) {
                continue;
            }
            if let Some(state) = app.current(kind, boot)? {
                plan.live_mib += state.mib;
                plan.steps.push(DiskPlan {
                    kind,
                    action: DiskAction::Stop(state),
                });
            }
        }
        Ok(plan)
    }

    fn for_start(app: &App, request: &Request, boot: &str, config: &'a Config) -> Result<Self> {
        let mut plan = Self {
            limit_mib: config.limit,
            ..Self::default()
        };
        for kind in DiskKind::ALL {
            let name = kind.name();
            // 单盘启动也要把另一盘的实际占用计入总量。
            let state = app.current(kind, boot)?;
            plan.live_mib += state.as_ref().map_or(0, |disk| disk.mib);
            if request.target.is_some_and(|target| target != kind) {
                continue;
            }
            match app.plan_disk(kind, request, config.disk(kind), state) {
                Ok(DiskAction::Keep) => {}
                Ok(action) => plan.steps.push(DiskPlan { kind, action }),
                Err(error) => {
                    eprintln!("Startup checks failed for {name}: {error:#}");
                    plan.failed = true;
                }
            }
        }
        plan.check_capacity()?;
        Ok(plan)
    }

    fn check_capacity(&self) -> Result<()> {
        let mut projected = self.live_mib;
        let mut creating = false;
        for step in &self.steps {
            if let Some(state) = step.action.stopping() {
                projected -= state.mib;
            }
            if let Some(disk) = step.action.creating() {
                projected += disk.mib;
                creating = true;
            }
        }
        if creating {
            capacity(projected, self.limit_mib)?;
        }
        Ok(())
    }

    fn confirm(&self) -> Result<()> {
        let paths: Vec<_> = self
            .steps
            .iter()
            .filter_map(|step| step.action.stopping().map(State::target))
            .collect();
        if !paths.is_empty() {
            confirm(&format!(
                "Unmounting {} will permanently erase all data on the selected disks.",
                paths.join(", ")
            ))?;
        }
        Ok(())
    }

    fn execute(mut self, app: &App, boot: &str) -> Result<()> {
        // 缩容和停盘先执行。旧盘卸载失败时保留其占用，扩容前重新计算。
        self.steps.sort_by_key(|step| step.action.change_mib());
        for step in self.steps {
            let kind = step.kind;
            let name = kind.name();
            let action = step.action;
            if let Some(disk) = action.creating() {
                let released = action.stopping().map_or(0, |state| state.mib);
                if let Err(error) = capacity(self.live_mib - released + disk.mib, self.limit_mib) {
                    eprintln!("Cannot create {name}: {error:#}");
                    self.failed = true;
                    continue;
                }
            }
            if let Some(state) = action.stopping() {
                if let Err(error) = app.stop(kind, state) {
                    eprintln!("Failed to unmount {name}: {error:#}");
                    self.failed = true;
                    continue;
                }
                self.live_mib -= state.mib;
            }
            let result = match action {
                DiskAction::Start(disk) | DiskAction::Restart(_, disk) => {
                    // 创建失败也可能留下待清理的设备，本轮继续预留这部分容量。
                    self.live_mib += disk.mib;
                    app.create(kind, disk, boot)
                        .and_then(|state| app.finish(kind, disk, &state))
                }
                DiskAction::Resume(state, disk) => app.finish(kind, disk, &state),
                _ => continue,
            };
            if let Err(error) = result {
                self.failed = true;
                eprintln!("Failed to start {name}: {error:#}");
            }
        }
        ensure!(
            !self.failed,
            "One or more operations failed. Successful changes remain in effect."
        );
        Ok(())
    }
}

impl App {
    pub fn manage(&mut self, request: Request) -> Result<ManageOutcome> {
        let start = Instant::now();
        let _lock = if request.action == Action::Status {
            self.status_lock()?
        } else {
            self.lock()?
        };
        let locked = Instant::now();
        let config = self.load();
        if let Ok(config) = &config {
            self.level = config.level;
            let loaded = Instant::now();
            self.log_elapsed("lock", locked - start);
            self.log_elapsed("configuration", loaded - locked);
        }
        // 停盘只依赖运行记录，即使配置损坏也要允许安全卸载。
        if request.action == Action::Stop {
            let boot = self.boot_session()?;
            let plan = Plan::for_stop(self, request.target, &boot)?;
            return self.run_plan(plan, &boot, request.yes);
        }

        let config = config?;
        if request.action == Action::Auto {
            let kind = request
                .target
                .context("No disk specified for automatic startup")?;
            ensure!(
                kind != DiskKind::Tmpfs || self.admin,
                "Automatic startup of tmpfs requires the system service"
            );
            let disk = config.disk(kind);
            if !disk.enabled || !disk.auto_start {
                return Ok(ManageOutcome::Done);
            }
        }

        let boot = self.boot_session()?;
        if request.action == Action::Status {
            self.status(request.target, &boot, &config)?;
            return Ok(ManageOutcome::Done);
        }
        let plan = self.timed("startup checks", || {
            Plan::for_start(self, &request, &boot, &config)
        })?;
        self.run_plan(plan, &boot, request.yes)
    }

    fn run_plan(
        &self,
        plan: Plan<'_>,
        boot: &str,
        skip_confirmation: bool,
    ) -> Result<ManageOutcome> {
        if !self.admin && plan.steps.iter().any(|step| step.kind == DiskKind::Tmpfs) {
            // 退出作用域释放锁，提权后的进程必须重新核对配置和挂载。
            return Ok(ManageOutcome::NeedsAdmin);
        }
        if !skip_confirmation {
            plan.confirm()?;
        }
        self.timed("execute plan", || plan.execute(self, boot))?;
        Ok(ManageOutcome::Done)
    }

    fn status(&self, target: Option<DiskKind>, boot: &str, config: &Config) -> Result<()> {
        for kind in DiskKind::ALL {
            let name = kind.name();
            if target.is_some_and(|selected| selected != kind) {
                continue;
            }
            let state = self.current(kind, boot)?;
            let disk = config.disk(kind);
            let running = match &state {
                None => "stopped".to_string(),
                Some(current) => {
                    if let Some(device) = current.interrupted_device() {
                        println!(
                            "APFS disk creation was interrupted on {device} ({} MiB). Run 'ramdisk stop apfs' to clean up, then try again.",
                            current.mib
                        );
                        continue;
                    }
                    let pending = if current.needs_initialization() {
                        " (initialization incomplete)"
                    } else {
                        ""
                    };
                    format!("running ({} MiB at {}){pending}", current.mib, current.path)
                }
            };
            println!(
                "{name}: {running} | Configuration: {}, {} MiB at {}",
                if disk.enabled { "enabled" } else { "disabled" },
                disk.mib,
                disk.path
            );
            if state.is_none()
                && disk.enabled
                && let Err(error) = self
                    .check_mount(kind, &disk.path)
                    .and_then(|_| self.available(&disk.path))
            {
                eprintln!("Mount point unavailable for {name}: {error:#}");
            }
        }
        Ok(())
    }

    fn plan_disk<'a>(
        &self,
        kind: DiskKind,
        request: &Request,
        disk: &'a Disk,
        state: Option<State>,
    ) -> Result<DiskAction<'a>> {
        let name = kind.name();
        if let Some(current) = &state
            && let Some(device) = current.interrupted_device()
        {
            bail!(
                "APFS disk creation was interrupted on {device} ({} MiB). Run 'ramdisk stop apfs' to clean up, then try again.",
                current.mib
            );
        }
        if request.action != Action::Restart {
            ensure!(
                disk.enabled || request.target.is_none(),
                "{name} is disabled"
            );
            if let Some(current) = state {
                if disk.enabled && current.needs_initialization() {
                    return Ok(DiskAction::Resume(current, disk));
                }
                self.log(
                    Level::Info,
                    format_args!(
                        "{name} is already running at {}. Run 'ramdisk restart {name}' to apply configuration changes.",
                        current.path
                    ),
                );
                return Ok(DiskAction::Keep);
            }
        }
        if !disk.enabled {
            return Ok(state.map_or(DiskAction::Keep, DiskAction::Stop));
        }
        if state
            .as_ref()
            .is_none_or(|current| current.path != disk.path)
        {
            self.check_mount(kind, &disk.path)?;
            self.available(&disk.path)?;
        }
        Ok(match state {
            Some(current) => DiskAction::Restart(current, disk),
            None => DiskAction::Start(disk),
        })
    }
}
