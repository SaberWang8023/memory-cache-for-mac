use crate::system::{self, App, VERSION, atomic, elevate, protected_file, uid};
use crate::{
    disk::DiskKind,
    manager::{Action, ManageOutcome, Request},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    io::{self, Read},
};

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

fn stdin_bytes() -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    io::stdin().take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 1024 * 1024, "Input exceeds 1 MiB");
    Ok(bytes)
}

impl Request {
    pub fn parse(args: &[&str]) -> Result<Self> {
        let Some((&command, options)) = args.split_first() else {
            bail!(HELP)
        };
        let action = match command {
            "start" => Action::Start,
            "stop" => Action::Stop,
            "restart" => Action::Restart,
            "status" => Action::Status,
            "_auto" => Action::Auto,
            _ => bail!("Invalid command or arguments.\n\n{HELP}"),
        };
        let mut target = None;
        let mut yes = false;
        for arg in options {
            if *arg == "--yes" && !yes && matches!(action, Action::Stop | Action::Restart) {
                yes = true;
            } else if let Some(kind) = DiskKind::ALL.into_iter().find(|kind| kind.name() == *arg)
                && target.is_none()
            {
                target = Some(kind);
            } else {
                bail!("Invalid argument {arg:?} for 'ramdisk {command}'.\n\n{HELP}");
            }
        }
        ensure!(
            action != Action::Auto || target.is_some(),
            "No disk specified for automatic startup.\n\n{HELP}"
        );
        Ok(Self {
            action,
            target,
            yes,
        })
    }
}

pub fn run(args: &[&str]) -> Result<()> {
    let request = match args {
        [] | ["--help" | "-h" | "help"] => {
            println!("{HELP}");
            return Ok(());
        }
        ["--version" | "-V"] => {
            println!("ramdisk {VERSION}");
            return Ok(());
        }
        ["_prepare", base, flag @ ("dirs" | "marker")] if uid() != 0 => {
            let paths = stdin_bytes()?;
            // 此子进程只执行本次准备工作。保留组和其他用户的掩码，确保新目录为 0700。
            unsafe {
                let mask = libc::umask(0o077);
                libc::umask(mask & 0o077);
            }
            if !system::prepare(base, std::str::from_utf8(&paths)?, *flag == "marker")? {
                println!("marker failed");
            }
            return Ok(());
        }
        ["_write", path] if uid() != 0 => {
            // 保持原有降权协议，只有固定的 APFS 运行记录可以使用写屏障。
            let data = stdin_bytes()?;
            return if *path == DiskKind::Apfs.state_file(system::BASE) {
                system::atomic_state(path, &data)
            } else {
                atomic(path, &data, 0o644)
            };
        }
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
        ["setup"] => return App::for_setup()?.install(),
        ["config"]
        | ["config", "--reset"]
        | ["validate"]
        | ["uninstall"]
        | ["uninstall", "--purge"]
        | ["_save", _] => None,
        _ => Some(Request::parse(args)?),
    };
    let start = std::time::Instant::now();
    let mut app = App::installed()?;
    let lookup = start.elapsed();
    let binary = app.binary();
    let uninstall = args[0] == "uninstall";
    if !uninstall || system::exists(&binary)? {
        protected_file(&binary)?;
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
            app.validate(&app.raw()?)?;
            println!("The configuration is valid.");
            Ok(())
        }
        _ => {
            let request = request.context("Missing disk command")?;
            let outcome = app.manage(request);
            app.log_elapsed("account and installation", lookup);
            app.log_elapsed("management total", start.elapsed());
            if outcome? == ManageOutcome::NeedsAdmin {
                return elevate(&binary, args, None);
            }
            Ok(())
        }
    }
}
