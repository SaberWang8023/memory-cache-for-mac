use crate::{
    config::{Config, Level, relative, size},
    disk::DiskKind,
    i18n::{color, tr},
    manager::{Action, Request},
    system::App,
};
use anyhow::Result;
use clap::{
    Arg, ArgAction, ColorChoice, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum,
    error::{ContextKind, ErrorKind},
};
use std::{collections::HashSet, fmt, io::Write};

#[derive(Debug)]
pub struct UsageError(String);

impl UsageError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    fn with_help(message: impl fmt::Display, command: Option<&str>) -> Self {
        let command = command.map_or_else(|| "ramdisk".into(), |name| format!("ramdisk {name}"));
        let hint = if crate::i18n::zh() {
            format!("运行 ‘{command} --help’ 查看用法。")
        } else {
            format!("For usage, run '{command} --help'.")
        };
        Self::new(format!("{message}\n{hint}"))
    }
}

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

pub enum Command {
    Done,
    Init(Options),
    Manage(Request),
    Uninstall { yes: bool, non_interactive: bool },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Backend {
    Tmpfs,
    Apfs,
}

impl From<Backend> for DiskKind {
    fn from(backend: Backend) -> Self {
        match backend {
            Backend::Tmpfs => Self::Tmpfs,
            Backend::Apfs => Self::Apfs,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Toggle {
    On,
    Off,
}

impl From<Toggle> for bool {
    fn from(value: Toggle) -> Self {
        matches!(value, Toggle::On)
    }
}

fn log_level(text: &str) -> Result<Level, &'static str> {
    Level::parse(text).ok_or("error, warn, info, debug")
}

#[derive(clap::Args, Debug)]
pub struct Options {
    #[arg(long, help = tr("使用脚本模式", "Run without interactive prompts"))]
    pub non_interactive: bool,
    #[arg(long, help = tr("立即应用需要重建的更改", "Apply changes that require recreation immediately"))]
    pub apply: bool,
    #[arg(long, help = tr("授权清空运行中的内存盘", "Authorize erasing the running RAM disk"))]
    pub yes: bool,
    #[arg(long = "type", value_name = "TYPE", hide_possible_values = true, help = tr("文件系统（tmpfs 或 apfs）", "File system (tmpfs or apfs)"))]
    backend: Option<Backend>,
    #[arg(long, value_name = "SIZE", help = tr("容量（auto、512M、4G 等）", "Capacity (auto, 512M, 4G, etc.)"))]
    size: Option<String>,
    #[arg(long, value_name = "PATH", conflicts_with = "name", help = tr("tmpfs 挂载目录", "tmpfs mount directory"))]
    mount_point: Option<String>,
    #[arg(long, value_name = "NAME", help = tr("APFS 卷名", "APFS volume name"))]
    name: Option<String>,
    #[arg(long, value_name = "ON/OFF", hide_possible_values = true, help = tr("开机或登录时自动启动（on 或 off）", "Start automatically at boot or login (on or off)"))]
    auto_start: Option<Toggle>,
    #[arg(long, value_name = "ON/OFF", hide_possible_values = true, help = tr("排除 Spotlight 索引（on 或 off）", "Exclude from Spotlight indexing (on or off)"))]
    exclude_from_spotlight: Option<Toggle>,
    #[arg(long = "directory", value_name = "PATH", help = tr("预建相对目录，可重复指定以替换列表", "Replace the list with one or more relative paths"))]
    directories: Vec<String>,
    #[arg(long, conflicts_with = "directories", help = tr("清空预建目录列表", "Clear the list of directories to create"))]
    clear_directories: bool,
    #[arg(long = "log-level", value_name = "LEVEL", value_parser = log_level, help = tr("日志级别（error、warn、info、debug）", "Log level (error, warn, info, debug)"))]
    level: Option<Level>,
}

impl Options {
    pub fn changes(&self) -> bool {
        self.backend.is_some()
            || self.size.is_some()
            || self.mount_point.is_some()
            || self.name.is_some()
            || self.auto_start.is_some()
            || self.exclude_from_spotlight.is_some()
            || !self.directories.is_empty()
            || self.clear_directories
            || self.level.is_some()
    }

    fn check_backend(&self, kind: DiskKind) -> Result<()> {
        let message = match kind {
            DiskKind::Tmpfs if self.name.is_some() => tr(
                "--name 仅适用于 APFS。",
                "--name is available only for APFS.",
            ),
            DiskKind::Apfs if self.mount_point.is_some() => tr(
                "--mount-point 仅适用于 tmpfs。",
                "--mount-point is available only for tmpfs.",
            ),
            _ => return Ok(()),
        };
        Err(UsageError::with_help(message, Some("init")).into())
    }

    fn check_args(&self) -> Result<()> {
        let usage = |msg| UsageError::with_help(msg, Some("init"));
        if !self.non_interactive && (self.changes() || self.apply || self.yes) {
            return Err(usage(tr(
                "配置参数、--apply 和 --yes 需与 --non-interactive 一同使用。",
                "Configuration options, --apply and --yes require --non-interactive.",
            ))
            .into());
        }
        if let Some(backend) = self.backend {
            self.check_backend(backend.into())?;
        }
        if self.size.as_deref().is_some_and(|v| size(v, 0).is_err()) {
            return Err(usage(tr(
                "--size 需要 auto 或以 M 或 G 结尾的正整数。",
                "--size requires auto or a positive integer followed by M or G.",
            ))
            .into());
        }
        let mut seen = HashSet::new();
        for dir in &self.directories {
            if relative(dir).is_err() || !seen.insert(dir) {
                let message = tr(
                    "--directory 需要安全且不重复的相对路径",
                    "--directory requires a safe, unique relative path",
                );
                return Err(
                    UsageError::with_help(format!("{message} {dir:?}"), Some("init")).into(),
                );
            }
        }
        Ok(())
    }

    pub fn merge(&self, app: &App, current: &Config) -> Result<Config> {
        let mut config = current.clone();
        let kind = self.backend.map_or(config.kind, Into::into);
        self.check_backend(kind)?;
        config.switch_backend(app, kind)?;
        if let Some(size) = &self.size {
            config.disk.size.clone_from(size);
        }
        if let Some(path) = &self.mount_point {
            config.disk.path.clone_from(path);
        }
        if let Some(name) = &self.name {
            config.disk.path = format!("{}/{name}", app.volumes);
        }
        if let Some(value) = self.auto_start {
            config.disk.auto_start = value.into();
        }
        if let Some(value) = self.exclude_from_spotlight {
            config.disk.exclude_from_spotlight = value.into();
        }
        if !self.directories.is_empty() || self.clear_directories {
            config.disk.directories.clone_from(&self.directories);
        }
        if let Some(level) = self.level {
            config.level = level;
        }
        app.validate(&mut config)?;
        Ok(config)
    }
}

#[derive(Parser)]
#[command(
    name = "ramdisk",
    version,
    disable_help_flag = true,
    disable_version_flag = true,
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: SubcommandArgs,
}

#[derive(Subcommand)]
enum SubcommandArgs {
    #[command(about = tr("初始化、升级或编辑配置", "Initialize, upgrade or edit settings"))]
    Init(Options),
    #[command(about = tr("启动内存盘", "Start the RAM disk"))]
    Start {
        #[arg(long, help = tr("使用脚本模式", "Run without interactive prompts"))]
        non_interactive: bool,
    },
    #[command(about = tr("停止内存盘并清空其数据", "Stop the RAM disk and erase its data"))]
    Stop(DangerOptions),
    #[command(about = tr("按保存的配置重建内存盘并清空其数据", "Recreate the RAM disk from saved settings and erase its data"))]
    Restart(DangerOptions),
    #[command(about = tr("查看内存盘和服务状态", "Show RAM disk and service status"))]
    Status,
    #[command(about = tr("清空内存盘并卸载服务", "Erase the RAM disk and uninstall the service"))]
    Uninstall(DangerOptions),
}

#[derive(clap::Args)]
struct DangerOptions {
    #[arg(long, help = tr("使用脚本模式", "Run without interactive prompts"))]
    non_interactive: bool,
    #[arg(long, help = tr("授权清空运行中的内存盘", "Authorize erasing the running RAM disk"))]
    yes: bool,
}

fn help_arg() -> Arg {
    Arg::new("help")
        .short('h')
        .long("help")
        .action(ArgAction::Help)
        .help(tr("显示帮助", "Show help"))
}

fn grammar() -> clap::Command {
    Cli::command()
        .color(if color() {
            ColorChoice::Auto
        } else {
            ColorChoice::Never
        })
        .subcommand_value_name("COMMAND")
        .help_template(tr(
            "用法\n  {usage}\n\n命令\n{subcommands}\n\n选项\n{options}\n",
            "Usage:\n  {usage}\n\nCommands:\n{subcommands}\n\nOptions:\n{options}\n",
        ))
        .arg(help_arg())
        .arg(
            Arg::new("version")
                .short('V')
                .long("version")
                .action(ArgAction::Version)
                .help(tr("显示版本", "Show the version")),
        )
        .mut_subcommands(|sub| {
            sub.arg(help_arg()).help_template(tr(
                "{about}\n\n用法\n  {usage}\n\n选项\n{options}\n",
                "{about}\n\nUsage:\n  {usage}\n\nOptions:\n{options}\n",
            ))
        })
}

fn usage_error(err: clap::Error, command: Option<&str>) -> UsageError {
    let context = |key| err.get(key).map(ToString::to_string).unwrap_or_default();
    let arg = context(ContextKind::InvalidArg);
    let value = context(ContextKind::InvalidValue);
    let message = match err.kind() {
        ErrorKind::InvalidSubcommand => {
            let label = tr("未知命令", "Unknown command");
            format!("{label} {:?}", context(ContextKind::InvalidSubcommand))
        }
        ErrorKind::UnknownArgument => format!("{} {arg}", tr("未知参数", "Unexpected argument")),
        ErrorKind::ArgumentConflict => {
            let prior = context(ContextKind::PriorArg);
            if prior.is_empty() || prior == arg {
                format!("{} {arg}", tr("重复指定参数", "Repeated argument"))
            } else {
                format!(
                    "{arg} {} {prior}",
                    tr("不能与以下参数一同使用：", "cannot be used with")
                )
            }
        }
        ErrorKind::InvalidValue if value.is_empty() => {
            format!("{arg} {}", tr("需要参数值。", "requires a value."))
        }
        ErrorKind::InvalidValue => {
            let values = context(ContextKind::ValidValue);
            let label = tr("参数值无效", "Invalid value");
            let allowed = tr("可选值", "Possible values");
            if values.is_empty() {
                format!("{label} {value:?} ({arg})")
            } else {
                format!("{label} {value:?} ({arg})\n{allowed} {values}")
            }
        }
        ErrorKind::ValueValidation if arg.starts_with("--log-level") => {
            format!(
                "{} {value:?} ({arg})\n{} error, warn, info, debug",
                tr("参数值无效", "Invalid value"),
                tr("可选值", "Possible values")
            )
        }
        _ => tr("命令行参数无效。", "Invalid command-line arguments.").into(),
    };
    UsageError::with_help(message, command)
}

fn manage(action: Action, non_interactive: bool, yes: bool) -> Command {
    Command::Manage(Request {
        action,
        yes,
        non_interactive,
    })
}

// 帮助和版本经常传给只读取前几行的管道。接收方主动关闭时结束输出即可。
fn printed(result: std::io::Result<()>) -> Result<Command> {
    match result {
        Ok(()) => Ok(Command::Done),
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(Command::Done),
        Err(error) => Err(error.into()),
    }
}

pub fn parse(args: &[&str]) -> Result<Command> {
    let mut cli = grammar();
    let Some(&first) = args.first() else {
        return printed(cli.print_help().and_then(|_| std::io::stdout().flush()));
    };
    if matches!(first, "setup" | "config" | "validate") {
        let removed = tr(
            "此命令已移除，请使用 ‘ramdisk init’。",
            "This command was removed. Use 'ramdisk init'.",
        );
        return Err(UsageError::new(format!("{first}: {removed}")).into());
    }
    let command = cli.find_subcommand(first).map(|_| first);
    let matches =
        match cli.try_get_matches_from(std::iter::once("ramdisk").chain(args.iter().copied())) {
            Ok(matches) => matches,
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
                ) =>
            {
                return printed(err.print());
            }
            Err(err) => return Err(usage_error(err, command).into()),
        };
    let input = Cli::from_arg_matches(&matches).map_err(|err| usage_error(err, command))?;
    Ok(match input.command {
        SubcommandArgs::Init(options) => {
            options.check_args()?;
            Command::Init(options)
        }
        SubcommandArgs::Start { non_interactive } => manage(Action::Start, non_interactive, false),
        SubcommandArgs::Stop(flags) => manage(Action::Stop, flags.non_interactive, flags.yes),
        SubcommandArgs::Restart(flags) => manage(Action::Restart, flags.non_interactive, flags.yes),
        SubcommandArgs::Status => manage(Action::Status, false, false),
        SubcommandArgs::Uninstall(flags) => Command::Uninstall {
            yes: flags.yes,
            non_interactive: flags.non_interactive,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_init_options_and_preserves_paths() -> Result<()> {
        let Command::Init(options) = parse(&[
            "init",
            "--non-interactive",
            "--type",
            "apfs",
            "--size",
            "2g",
            "--name",
            "临时 盘",
            "--auto-start",
            "off",
            "--exclude-from-spotlight",
            "on",
            "--directory",
            "下载,资料",
            "--directory",
            "Cache/Chrome",
            "--log-level",
            "debug",
            "--apply",
            "--yes",
        ])?
        else {
            panic!("应返回初始化选项")
        };
        assert!(options.non_interactive && options.apply && options.yes && options.changes());
        assert_eq!(options.backend.map(DiskKind::from), Some(DiskKind::Apfs));
        assert_eq!(options.size.as_deref(), Some("2g"));
        assert_eq!(options.name.as_deref(), Some("临时 盘"));
        assert_eq!(options.auto_start.map(bool::from), Some(false));
        assert_eq!(options.exclude_from_spotlight.map(bool::from), Some(true));
        assert_eq!(options.directories, ["下载,资料", "Cache/Chrome"]);
        assert_eq!(options.level, Some(Level::Debug));
        Ok(())
    }

    #[test]
    fn distinguishes_config_changes_from_operational_flags() -> Result<()> {
        for (args, changes) in [
            (&["init"][..], false),
            (
                &["init", "--non-interactive", "--apply", "--yes"][..],
                false,
            ),
            (
                &["init", "--non-interactive", "--clear-directories"][..],
                true,
            ),
        ] {
            let Command::Init(options) = parse(args)? else {
                panic!("应返回初始化选项")
            };
            assert_eq!(options.changes(), changes);
        }
        Ok(())
    }

    #[test]
    fn rejects_invalid_public_arguments() {
        for args in [
            &["init", "--apply"][..],
            &[
                "init",
                "--non-interactive",
                "--type",
                "tmpfs",
                "--name",
                "RAM",
            ],
            &[
                "init",
                "--non-interactive",
                "--type",
                "apfs",
                "--mount-point",
                "~/RAM",
            ],
            &[
                "init",
                "--non-interactive",
                "--clear-directories",
                "--directory",
                "Cache",
            ],
            &[
                "init",
                "--non-interactive",
                "--directory",
                "Cache",
                "--directory",
                "Cache",
            ],
            &["init", "--non-interactive", "--directory", "../Cache"],
            &["init", "--non-interactive", "--auto-start", "true"],
            &["init", "--non-interactive", "--size", "1GB"],
            &["init", "--non-interactive", "--log-level", "trace"],
            &["init", "--keep"],
            &["start", "--yes"],
            &["status", "--non-interactive"],
            &["stop", "apfs"],
            &["stop", "--yes", "--yes"],
            &["uninstall", "--purge"],
            &["help"],
        ] {
            assert!(
                matches!(parse(args), Err(err) if err.is::<UsageError>()),
                "{args:?}"
            );
        }
    }

    #[test]
    fn public_management_commands_do_not_take_a_backend() -> Result<()> {
        let Command::Manage(request) = parse(&["restart", "--yes", "--non-interactive"])? else {
            panic!("应返回管理请求")
        };
        assert!(request.action == Action::Restart);
        assert!(request.yes && request.non_interactive);
        assert!(matches!(
            parse(&["uninstall", "--non-interactive", "--yes"])?,
            Command::Uninstall {
                yes: true,
                non_interactive: true
            }
        ));
        Ok(())
    }
}
