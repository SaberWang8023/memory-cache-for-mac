mod config;
mod disk;
mod setup;
mod system;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail, ensure};
use config::{Level, NAMES, TMP, capacity};
use disk::State;
use std::{
    env, fs,
    io::{self, Read},
    process::ExitCode,
};
use system::{App, VERSION, atomic, confirm, elevate, protected, uid};

const HELP: &str = "用法
  ramdisk setup                         安装或更新系统服务
  ramdisk config [--reset]              编辑或恢复默认配置
  ramdisk validate                      校验配置
  ramdisk status [tmpfs|apfs]           查看运行状态
  ramdisk start [tmpfs|apfs]            启动已启用的盘
  ramdisk stop [tmpfs|apfs] [--yes]     停止并丢弃盘内数据
  ramdisk restart [tmpfs|apfs] [--yes]  重建并丢弃盘内数据
  ramdisk uninstall [--purge]           卸载服务，可同时清除配置
  ramdisk --version                     查看版本";

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    match cli(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("错误：{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn stdin_bytes() -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    io::stdin().take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 1024 * 1024, "输入数据过大");
    Ok(bytes)
}

#[derive(Debug, PartialEq)]
struct Request<'a> {
    action: &'a str,
    target: Option<usize>,
    yes: bool,
}

impl<'a> Request<'a> {
    fn parse(args: &[&'a str]) -> Result<Self> {
        let mut r = Self {
            action: args[0],
            target: None,
            yes: false,
        };
        for arg in &args[1..] {
            if *arg == "--yes" && !r.yes && matches!(r.action, "stop" | "restart") {
                r.yes = true;
            } else if let Some(i) = NAMES.iter().position(|n| n == arg)
                && r.target.is_none()
            {
                r.target = Some(i);
            } else {
                bail!(HELP);
            }
        }
        ensure!(r.action != "_auto" || r.target.is_some(), HELP);
        Ok(r)
    }
}

fn cli(args: &[&str]) -> Result<()> {
    match args {
        [] | ["--help" | "-h" | "help"] => {
            println!("{HELP}");
            return Ok(());
        }
        ["--version" | "-V"] => {
            println!("ramdisk {VERSION}");
            return Ok(());
        }
        ["_write", path] if uid() != 0 => return atomic(path, &stdin_bytes()?, 0o644),
        ["setup"] if uid() != 0 => {
            return elevate(
                env::current_exe()?
                    .canonicalize()?
                    .to_str()
                    .context("程序路径无效")?,
                args,
                None,
            );
        }
        ["setup"] => return App::new(true)?.install(),
        ["config"]
        | ["config", "--reset"]
        | ["validate"]
        | ["uninstall"]
        | ["uninstall", "--purge"]
        | ["_save", _] => {}
        ["start" | "stop" | "restart" | "status" | "_auto", ..] => {
            Request::parse(args)?;
        }
        _ => bail!(HELP),
    }
    let mut app = App::new(false)?;
    let binary = app.binary();
    let uninstall = args[0] == "uninstall";
    if !uninstall || system::exists(&binary)? {
        protected(&binary, false)?;
        if fs::read_to_string(format!("{}/version", app.base))
            .ok()
            .as_deref()
            != Some(VERSION)
        {
            eprintln!("系统副本与命令版本不同，请运行 ramdisk setup");
            ensure!(
                matches!(args[0], "status" | "stop" | "uninstall" | "validate"),
                "请先更新系统副本"
            );
        }
    }
    match args {
        ["uninstall", ..] if !app.admin => {
            let exe = if system::exists(&binary)? {
                binary
            } else {
                env::current_exe()?.to_str().context("程序路径无效")?.into()
            };
            elevate(&exe, args, None)
        }
        ["uninstall", ..] => app.uninstall(args.len() == 2),
        ["config", ..] => app.edit(args.len() == 2),
        ["_save", hash] => app.save(hash, &stdin_bytes()?),
        ["validate"] => {
            app.load(true)?;
            println!("配置有效");
            Ok(())
        }
        _ => {
            let request = Request::parse(args)?;
            if app.manage(request)? {
                return elevate(&binary, args, None);
            }
            Ok(())
        }
    }
}

impl App {
    // 返回 true 时锁已释放，提权后从头核对配置和挂载。
    fn manage(&mut self, r: Request<'_>) -> Result<bool> {
        let _lock = self.lock()?;
        let mut action = r.action;
        let check_capacity = !matches!(action, "stop" | "status");
        // 配置和总容量全局校验，实际挂载点只在目标盘启动前检查。
        let config = match self.load(false) {
            Ok(c) => {
                self.level = c.level;
                Some(c)
            }
            Err(_) if action == "stop" => None,
            Err(e) => return Err(e),
        };
        if action == "_auto" {
            let i = r.target.context("缺少自动启动目标")?;
            ensure!(i != TMP || self.admin, "tmpfs 自启需要系统服务");
            let d = &config.as_ref().unwrap().disks[i];
            if !d.enabled || !d.auto_start {
                return Ok(false);
            }
            action = "start";
        }
        let boot = self.sysctl("kern.bootsessionuuid")?;
        let mut states: [Option<State>; 2] = [None, None];
        let mut starting = [false; 2];
        let mut stopping = [false; 2];
        let mut resume = [false; 2];
        let mut failed = [false; 2];
        let mut total = 0;
        for (i, name) in NAMES.iter().enumerate() {
            let selected = r.target.is_none_or(|target| i == target);
            if !selected && !check_capacity {
                continue;
            }
            states[i] = self
                .current(i, &boot)
                .with_context(|| format!("无法核实 {name} 状态"))?;
            let state = states[i].as_ref();
            let actual = state.map_or(0, |s| s.mib);
            total += actual;
            if !selected {
                continue;
            }
            if action == "stop" {
                stopping[i] = state.is_some();
                continue;
            }
            if let Some(device) = state.and_then(State::interrupted_device) {
                let message = format!(
                    "APFS 设备 {device}（{actual} MiB）创建中断，请执行 ramdisk stop apfs 清理后重试"
                );
                if action == "status" {
                    println!("{message}");
                } else {
                    eprintln!("{message}");
                    failed[i] = true;
                }
                continue;
            }
            let d = &config.as_ref().unwrap().disks[i];
            if action == "status" {
                let running = state.map_or_else(
                    || "未运行".to_string(),
                    |s| {
                        format!(
                            "运行中 {} MiB {}{}",
                            s.mib,
                            s.path,
                            if s.pending {
                                "（初始化未完成）"
                            } else {
                                ""
                            }
                        )
                    },
                );
                println!(
                    "{name} {running}，配置{} {} MiB {}",
                    if d.enabled { "已启用" } else { "已禁用" },
                    d.mib,
                    d.path
                );
                if state.is_none()
                    && d.enabled
                    && let Err(e) = self
                        .check_mount(i, &d.path, true)
                        .and_then(|_| self.available(&d.path))
                {
                    eprintln!("{name} 挂载点不可用，{e:#}");
                }
                continue;
            }
            if action == "start" {
                ensure!(d.enabled || r.target.is_none(), "{name} 已禁用");
                if let Some(s) = state {
                    resume[i] = d.enabled && s.pending;
                    if !resume[i] {
                        self.log(
                            Level::Info,
                            format_args!("{name} 已在运行 {}，如需应用配置请使用 restart", s.path),
                        );
                    }
                    continue;
                }
            }
            if d.enabled {
                if state.is_none_or(|s| s.path != d.path)
                    && let Err(e) = self
                        .check_mount(i, &d.path, true)
                        .and_then(|_| self.available(&d.path))
                {
                    eprintln!("{name} 启动预检失败，{e:#}");
                    failed[i] = true;
                    continue;
                }
                starting[i] = true;
                total += d.mib;
            }
            if action == "restart" && state.is_some() {
                stopping[i] = true;
                total -= actual;
            }
        }
        if starting.contains(&true) {
            capacity(total, config.as_ref().unwrap().limit)?;
        }
        if !self.admin && (starting[TMP] || stopping[TMP] || resume[TMP]) {
            return Ok(true);
        }
        if stopping.contains(&true) && !r.yes {
            let paths: Vec<_> = states
                .iter()
                .enumerate()
                .filter(|(i, _)| stopping[*i])
                .map(|(_, s)| s.as_ref().unwrap().target())
                .collect();
            confirm(&format!(
                "即将卸载 {}，盘内全部数据将永久丢失。",
                paths.join("、")
            ))?;
        }
        for (i, name) in NAMES.iter().enumerate() {
            if stopping[i] {
                match self.stop(i, states[i].as_ref().unwrap()) {
                    Ok(()) => states[i] = None,
                    Err(e) => {
                        failed[i] = true;
                        eprintln!("{name} 卸载失败，{e:#}");
                    }
                }
            }
        }
        for (i, name) in NAMES.iter().enumerate() {
            if failed[i] || !(starting[i] || resume[i]) {
                continue;
            }
            let c = config.as_ref().unwrap();
            let d = &c.disks[i];
            let result = (|| -> Result<()> {
                if starting[i] {
                    let live: u64 = states.iter().flatten().map(|s| s.mib).sum();
                    capacity(live + d.mib, c.limit)?;
                    states[i] = Some(self.create(i, d, &boot)?);
                }
                self.finish(i, d, states[i].as_ref().unwrap())
            })();
            if let Err(e) = result {
                failed[i] = true;
                eprintln!("{name} 启动失败，{e:#}");
            }
        }
        ensure!(!failed.contains(&true), "部分操作失败，已保留成功的结果");
        Ok(false)
    }
}
