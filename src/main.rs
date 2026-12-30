mod args;
mod cli;
mod config;
mod disk;
mod i18n;
mod init;
mod manager;
mod setup;
mod system;
#[cfg(test)]
mod tests;
mod ui;

use std::{env, process::ExitCode};

fn main() -> ExitCode {
    let service = env::args_os().nth(1).is_some_and(|s| s == "_auto");
    if service {
        i18n::service_mode();
    }
    let Ok(args) = env::args_os()
        .skip(1)
        .map(|s| s.into_string())
        .collect::<Result<Vec<_>, _>>()
    else {
        let message = i18n::tr("参数必须是有效的 UTF-8。", "Arguments must be valid UTF-8.");
        if service {
            system::write_log(std::io::stderr().lock(), config::Level::Error, message);
        } else {
            eprintln!("{message}");
        }
        return ExitCode::from(2);
    };
    match cli::run(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.is::<cli::Reported>() => ExitCode::FAILURE,
        Err(error) if error.is::<ui::Interrupted>() => ExitCode::from(130),
        Err(error) => {
            let usage = error.is::<args::UsageError>();
            if service {
                system::write_log(
                    std::io::stderr().lock(),
                    config::Level::Error,
                    format_args!("{error:#}"),
                );
            } else {
                eprintln!("{}: {error:#}", i18n::tr("错误", "Error"));
            }
            ExitCode::from(if usage { 2 } else { 1 })
        }
    }
}
