use crate::{
    args::{self, Command},
    config::Config,
    disk::{self, DiskKind},
    i18n::tr,
    init,
    manager::{Action, ManageOutcome},
    system::{self, App, VERSION, atomic, elevate, exists, protected_file, uid},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    io::{self, Read},
    os::unix::process::CommandExt,
    path::Path,
    process,
};

#[derive(Debug)]
pub struct Reported;
impl std::fmt::Display for Reported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Service operation failed")
    }
}
impl std::error::Error for Reported {}

fn stdin_bytes() -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    io::stdin().take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 1024 * 1024, "Input exceeds 1 MiB");
    Ok(bytes)
}

fn automatic(args: &[&str]) -> Result<()> {
    // launchd 参数只描述当前注册的任务，执行前仍读取磁盘上的唯一配置。
    let mut app = App::installed()?;
    let config: Config = app.parse_arguments(args, true)?;
    app.auto_start(&config)
}

pub fn run(args: &[&str]) -> Result<()> {
    match args {
        ["_prepare", base, flag @ ("dirs" | "marker")] if uid() != 0 => {
            let paths = stdin_bytes()?;
            // 掩码变更只影响这个降权的准备子进程。
            unsafe {
                let mask = libc::umask(0o077);
                libc::umask(mask & 0o077);
            }
            if !system::prepare(base, std::str::from_utf8(&paths)?, *flag == "marker")? {
                println!("marker failed");
            }
            return Ok(());
        }
        ["_mount-point", "create", path] if uid() != 0 => {
            if let Some(id) = disk::tmpfs_mount_point(path, None)? {
                println!("{id}")
            }
            return Ok(());
        }
        ["_mount-point", "clean", path, id] if uid() != 0 => {
            disk::tmpfs_mount_point(path, Some(id))?;
            return Ok(());
        }
        ["_write", path] if uid() != 0 => {
            let data = stdin_bytes()?;
            return if *path == DiskKind::Apfs.state_file(system::BASE) {
                system::atomic_state(path, &data)
            } else {
                atomic(path, &data, 0o644)
            };
        }
        ["_commit"] if uid() == 0 => return init::commit(&stdin_bytes()?),
        ["_auto", ..] if args.len() > 1 => return automatic(args),
        _ => {}
    }
    let command = args::parse(args)?;
    match command {
        Command::Done => return Ok(()),
        Command::Init(options) => return init::run(&options),
        _ => {}
    }
    if let Command::Uninstall {
        yes: false,
        non_interactive,
    } = command
        && (non_interactive || !crate::ui::terminal())
    {
        return Err(args::UsageError::new(tr(
            "无交互终端或脚本卸载需要 --yes。",
            "Uninstall without interaction requires --yes.",
        ))
        .into());
    }
    let mut app = App::installed()?;
    app.reject_legacy()?;
    let binary = app.binary();
    let current = env::current_exe()?.canonicalize()?;
    let present = exists(&binary)?;
    let verified = if present {
        protected_file(&binary)
    } else {
        Err(anyhow::anyhow!(tr(
            "系统副本缺失，请运行 ramdisk init",
            "System copy missing. Run ramdisk init."
        )))
    };
    if let Err(error) = verified {
        if let Command::Manage(request) = &command
            && request.action == Action::Status
        {
            let _lock = app.status_lock()?;
            eprintln!("{error:#}");
            app.status(&app.load())?;
            return Err(Reported.into());
        }
        if present || !matches!(command, Command::Uninstall { .. }) {
            return Err(error);
        }
    } else {
        if current != Path::new(&binary) {
            // 由已安装副本自己核实版本，避免一次额外的 --version 进程。
            let error = process::Command::new(&binary)
                .args(args)
                .env("RAMDISK_CALLER_VERSION", VERSION)
                .exec();
            return Err(error.into());
        }
        if let Ok(version) = env::var("RAMDISK_CALLER_VERSION")
            && version != VERSION
        {
            eprintln!(
                "{} {version} / {} {VERSION}",
                tr("命令版本", "CLI"),
                tr("已安装版本", "Installed")
            );
            let message = tr(
                "请使用新版命令运行 ramdisk init 完成升级",
                "Run ramdisk init with the newer CLI to update.",
            );
            ensure!(
                matches!(args.first(), Some(&"status" | &"stop" | &"uninstall")),
                message
            );
            eprintln!("{message}");
        }
    }

    let non_interactive = match command {
        Command::Uninstall {
            yes,
            non_interactive,
        } => {
            if app.admin {
                return init::uninstall(&app, yes, non_interactive);
            }
            non_interactive
        }
        Command::Manage(request) => {
            let quiet = request.non_interactive;
            if app.manage(request)? == ManageOutcome::Done {
                return Ok(());
            }
            quiet
        }
        _ => bail!("Invalid dispatch"),
    };
    ensure!(!app.admin, "Could not complete privileged operation");
    elevate(
        current.to_str().context("Invalid executable path")?,
        args,
        None,
        non_interactive,
    )
}
