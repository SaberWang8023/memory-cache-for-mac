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

const HELP: &str = "Usage:
  ramdisk setup                         Install or update the system services
  ramdisk config [--reset]              Edit the configuration or restore defaults
  ramdisk validate                      Validate the configuration
  ramdisk status [tmpfs|apfs]           Show disk status
  ramdisk start [tmpfs|apfs]            Start enabled disks
  ramdisk stop [tmpfs|apfs] [--yes]     Stop disks and erase all their data
  ramdisk restart [tmpfs|apfs] [--yes]  Recreate disks and erase all their data
  ramdisk uninstall [--purge]           Remove services and optionally erase settings
  ramdisk --version                     Show the version";

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    match cli(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn stdin_bytes() -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    io::stdin().take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 1024 * 1024, "Input exceeds 1 MiB");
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
                bail!(
                    "Invalid argument {arg:?} for 'ramdisk {}'.\n\n{HELP}",
                    r.action
                );
            }
        }
        ensure!(
            r.action != "_auto" || r.target.is_some(),
            "No disk specified for automatic startup.\n\n{HELP}"
        );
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
                    .context("Invalid executable path")?,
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
        _ => bail!("Invalid command or arguments.\n\n{HELP}"),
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
            eprintln!(
                "The installed version differs from the CLI version. Run 'ramdisk setup' to update it."
            );
            ensure!(
                matches!(args[0], "status" | "stop" | "uninstall" | "validate"),
                "Update the installed version first"
            );
        }
    }
    match args {
        ["uninstall", ..] if !app.admin => {
            let exe = if system::exists(&binary)? {
                binary
            } else {
                env::current_exe()?
                    .to_str()
                    .context("Invalid executable path")?
                    .into()
            };
            elevate(&exe, args, None)
        }
        ["uninstall", ..] => app.uninstall(args.len() == 2),
        ["config", ..] => app.edit(args.len() == 2),
        ["_save", hash] => app.save(hash, &stdin_bytes()?),
        ["validate"] => {
            app.load(true)?;
            println!("The configuration is valid.");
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
            let i = r
                .target
                .context("No disk specified for automatic startup")?;
            ensure!(
                i != TMP || self.admin,
                "Automatic startup of tmpfs requires the system service"
            );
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
                .with_context(|| format!("Could not verify the status of {name}"))?;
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
                    "APFS disk creation was interrupted on {device} ({actual} MiB). Run 'ramdisk stop apfs' to clean up, then try again."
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
                    || "stopped".to_string(),
                    |s| {
                        format!(
                            "running ({} MiB at {}){}",
                            s.mib,
                            s.path,
                            if s.pending {
                                " (initialization incomplete)"
                            } else {
                                ""
                            }
                        )
                    },
                );
                println!(
                    "{name}: {running} | Configuration: {}, {} MiB at {}",
                    if d.enabled { "enabled" } else { "disabled" },
                    d.mib,
                    d.path
                );
                if state.is_none()
                    && d.enabled
                    && let Err(e) = self
                        .check_mount(i, &d.path, true)
                        .and_then(|_| self.available(&d.path))
                {
                    eprintln!("Mount point unavailable for {name}: {e:#}");
                }
                continue;
            }
            if action == "start" {
                ensure!(d.enabled || r.target.is_none(), "{name} is disabled");
                if let Some(s) = state {
                    resume[i] = d.enabled && s.pending;
                    if !resume[i] {
                        self.log(
                            Level::Info,
                            format_args!("{name} is already running at {}. Run 'ramdisk restart {name}' to apply configuration changes.", s.path),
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
                    eprintln!("Startup checks failed for {name}: {e:#}");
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
                "Unmounting {} will permanently erase all data on the selected disks.",
                paths.join(", ")
            ))?;
        }
        for (i, name) in NAMES.iter().enumerate() {
            if stopping[i] {
                match self.stop(i, states[i].as_ref().unwrap()) {
                    Ok(()) => states[i] = None,
                    Err(e) => {
                        failed[i] = true;
                        eprintln!("Failed to unmount {name}: {e:#}");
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
                eprintln!("Failed to start {name}: {e:#}");
            }
        }
        ensure!(
            !failed.contains(&true),
            "One or more operations failed. Successful changes remain in effect."
        );
        Ok(false)
    }
}
