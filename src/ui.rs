mod form;

pub use form::edit;

use crate::{
    args::UsageError,
    config::Config,
    disk::LiveDisk,
    i18n::{color, tr},
};
use anyhow::Result;
use console::{Key, Term, truncate_str};
use dialoguer::Input;
use std::{
    fmt,
    io::{self, IsTerminal},
    mem::MaybeUninit,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Debug)]
pub struct Interrupted;

impl fmt::Display for Interrupted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(tr("操作已中断。", "Interrupted."))
    }
}

impl std::error::Error for Interrupted {}

pub fn terminal() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

fn require_terminal() -> Result<()> {
    if terminal() {
        return Ok(());
    }
    Err(UsageError::new(tr(
        "此操作需要交互终端，脚本请使用 --non-interactive。",
        "An interactive terminal is required. For scripts, use --non-interactive.",
    ))
    .into())
}

static PROMPT_INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn prompt_sigint(_: libc::c_int) {
    PROMPT_INTERRUPTED.store(true, Ordering::Relaxed);
}

fn prompt<T>(term: &Term, operation: impl FnOnce() -> io::Result<T>) -> Result<T> {
    // Dialoguer 使用的 console 输入在还原终端模式后重新触发 SIGINT。
    // 保留该信号及对应 I/O 错误，由入口统一返回退出码 130。
    PROMPT_INTERRUPTED.store(false, Ordering::Relaxed);
    let mut previous = MaybeUninit::uninit();
    // sigemptyset 初始化掩码，这里不设置 SA_RESTART，外部 SIGINT 也能终止阻塞读取。
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = prompt_sigint as *const () as usize;
    if unsafe {
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGINT, &action, previous.as_mut_ptr())
    } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let result = operation();
    if unsafe { libc::sigaction(libc::SIGINT, previous.as_ptr(), std::ptr::null_mut()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    if PROMPT_INTERRUPTED.load(Ordering::Relaxed)
        || result
            .as_ref()
            .is_err_and(|err| err.kind() == io::ErrorKind::Interrupted)
    {
        let _ = term.write_line("");
        return Err(Interrupted.into());
    }
    Ok(result?)
}

fn select(prompt_text: &str, items: &[impl AsRef<str>], default: usize) -> Result<Option<usize>> {
    require_terminal()?;
    let term = Term::stderr();
    prompt(&term, || {
        term.write_line(prompt_text)?;
        let mut selected = default;
        loop {
            // 按显示列截断单行项目。完整路径在输入和确认时展示。
            let (rows, columns) = term.size();
            let width = usize::from(columns).saturating_sub(3).max(1);
            let page_size = usize::from(rows).saturating_sub(2).max(1);
            let start = selected / page_size * page_size;
            let end = (start + page_size).min(items.len());
            for (index, item) in items.iter().enumerate().take(end).skip(start) {
                let marker = if index == selected { '>' } else { ' ' };
                let label = truncate_str(item.as_ref(), width, "…");
                term.write_line(&format!("{marker} {label}"))?;
            }
            loop {
                if PROMPT_INTERRUPTED.load(Ordering::Relaxed) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let key = term.read_key_raw()?;
                match key {
                    Key::ArrowUp | Key::BackTab => {
                        selected = selected.checked_sub(1).unwrap_or(items.len() - 1);
                    }
                    Key::ArrowDown | Key::Tab => selected = (selected + 1) % items.len(),
                    Key::Enter => return Ok(Some(selected)),
                    Key::Escape => return Ok(None),
                    Key::CtrlC => return Err(io::ErrorKind::Interrupted.into()),
                    _ => continue,
                }
                term.clear_last_lines(end - start)?;
                break;
            }
        }
    })
}

fn input(prompt_text: &str, default: Option<&str>) -> Result<String> {
    require_terminal()?;
    let term = Term::stderr();
    if let Some(value) = default {
        eprintln!("{} {value}", tr("回车保留当前值", "Press Enter to keep"));
    }
    let mut input = Input::<String>::new()
        .with_prompt(prompt_text)
        .allow_empty(true)
        .show_default(false)
        .report(false);
    if let Some(value) = default {
        input = input.default(value.to_owned());
    }
    prompt(&term, || input.interact_on(&term).map_err(Into::into))
}

fn on_off(value: bool) -> &'static str {
    if value {
        tr("开启", "On")
    } else {
        tr("关闭", "Off")
    }
}

pub fn approve(prompt: &str) -> Result<bool> {
    confirm_choice(prompt, false)
}

fn confirm_choice(prompt: &str, default: bool) -> Result<bool> {
    Ok(select(
        prompt,
        &[tr("继续", "Continue"), tr("取消", "Cancel")],
        usize::from(!default),
    )? == Some(0))
}

pub fn require_confirmation(message: &str) -> Result<()> {
    anyhow::ensure!(
        dangerous(message)?,
        tr("操作已取消。", "Operation canceled.")
    );
    Ok(())
}

pub fn dangerous(message: &str) -> Result<bool> {
    require_terminal()?;
    eprintln!("{message}");
    Ok(input(
        tr(
            "输入小写 yes 确认，其他输入将取消",
            "Type lowercase yes to confirm. Any other input cancels",
        ),
        None,
    )? == "yes")
}

pub fn capacity(config: &Config) -> String {
    if crate::i18n::zh() {
        format!("{}（{} MiB）", config.disk.size, config.disk.mib)
    } else {
        format!("{} ({} MiB)", config.disk.size, config.disk.mib)
    }
}

fn show_field(label: &str, before: Option<&str>, after: &str) {
    match before {
        Some(value) if value != after => eprintln!("  {label}\n    − {value}\n    + {after}"),
        None => eprintln!("  {label}\n    {after}"),
        _ => {}
    }
}

fn show_config(old: Option<&Config>, new: &Config) {
    let heading = if old.is_some() {
        tr("配置变更", "Settings changes")
    } else {
        tr("配置摘要", "Settings summary")
    };
    if color() {
        eprintln!(
            "\n{}",
            console::style(heading)
                .bold()
                .for_stderr()
                .force_styling(true)
        );
    } else {
        eprintln!("\n{heading}");
    }
    show_field(
        tr("文件系统", "File system"),
        old.map(|c| c.kind.name()),
        new.kind.name(),
    );
    let previous = old.map(capacity);
    show_field(tr("容量", "Capacity"), previous.as_deref(), &capacity(new));
    show_field(
        tr("挂载路径", "Mount path"),
        old.map(|c| c.disk.path.as_str()),
        &new.disk.path,
    );
    show_field(
        tr("自动启动", "Automatic startup"),
        old.map(|c| on_off(c.disk.auto_start)),
        on_off(new.disk.auto_start),
    );
    show_field(
        tr("排除 Spotlight 索引", "Exclude from Spotlight indexing"),
        old.map(|c| on_off(c.disk.exclude_from_spotlight)),
        on_off(new.disk.exclude_from_spotlight),
    );
    if old.is_none_or(|c| c.disk.directories != new.disk.directories) {
        eprintln!("  {}", tr("预建目录", "Directories to create"));
        let before = old.map(|c| c.disk.directories.as_slice());
        if let Some(before) = before {
            for dir in before {
                if !new.disk.directories.contains(dir) {
                    eprintln!("    − {dir}");
                }
            }
        }
        if new.disk.directories.is_empty() {
            eprintln!("    {}", tr("空列表", "Empty list"));
        }
        for dir in &new.disk.directories {
            let prefix = if before.is_some_and(|dirs| !dirs.contains(dir)) {
                "+ "
            } else {
                ""
            };
            eprintln!("    {prefix}{dir}");
        }
    }
    show_field(
        tr("日志级别", "Log level"),
        old.map(|c| c.level.name()),
        new.level.name(),
    );
    eprintln!();
}

pub fn confirm(
    old: Option<&Config>,
    new: &Config,
    live: Option<&LiveDisk>,
    fresh: bool,
) -> Result<Option<bool>> {
    show_config(old, new);
    let Some(LiveDisk { kind, state }) = live else {
        let (message, title) = if fresh {
            (
                tr(
                    "保存配置后将立即创建内存盘。",
                    "Saving these settings will create the RAM disk immediately.",
                ),
                tr("保存并创建？", "Save and create the RAM disk?"),
            )
        } else {
            (
                tr(
                    "保存配置后内存盘仍处于停止状态。",
                    "The RAM disk will remain stopped when these settings are saved.",
                ),
                tr("保存配置？", "Save settings?"),
            )
        };
        eprintln!("{message}");
        return Ok(confirm_choice(title, fresh)?.then_some(false));
    };
    eprintln!(
        "{} {} ({} MiB)",
        tr("运行中的内存盘", "Running RAM disk"),
        state.path,
        state.mib
    );
    let rebuild = || -> Result<Option<bool>> {
        let warning = tr(
            "立即重建将永久清空以下路径的盘内数据",
            "Recreating the RAM disk now will permanently erase all data at",
        );
        Ok(dangerous(&format!("{warning} {}", state.path))?.then_some(true))
    };
    if *kind != new.kind {
        eprintln!(
            "{} {}",
            tr("切换后端后将使用", "The new file system will mount at"),
            new.disk.path
        );
        return rebuild();
    }

    let changed =
        old.is_none_or(|old| old.disk.path != new.disk.path || old.disk.size != new.disk.size);
    if changed && (state.path != new.disk.path || state.mib != new.disk.mib) {
        eprintln!(
            "{} {}",
            tr("新配置的挂载路径", "Mount path in the new settings"),
            new.disk.path
        );
        eprintln!(
            "{}",
            tr(
                "立即重建将清空当前内存盘，延迟应用将保留当前数据。",
                "Recreating now erases the current RAM disk. Applying at the next mount preserves its data for now."
            )
        );
        return match select(
            tr(
                "如何应用容量或挂载路径变更？",
                "When should the capacity or mount path change take effect?",
            ),
            &[
                tr("保存，下次挂载时生效", "Save and apply at the next mount"),
                tr("保存并立即重建", "Save and recreate now"),
                tr("取消", "Cancel"),
            ],
            0,
        )? {
            Some(0) => Ok(Some(false)),
            Some(1) => rebuild(),
            _ => Ok(None),
        };
    }

    eprintln!(
        "{}",
        tr(
            "本次保存保留运行中的内存盘数据。",
            "Saving now preserves the data on the running RAM disk."
        )
    );
    if old.is_some_and(|old| old.disk.exclude_from_spotlight != new.disk.exclude_from_spotlight) {
        eprintln!(
            "{}",
            tr(
                "Spotlight 偏好在下次建盘时生效。",
                "The Spotlight preference takes effect when the RAM disk is next created."
            )
        );
    }
    if old.is_some_and(|old| {
        old.disk
            .directories
            .iter()
            .any(|d| !new.disk.directories.contains(d))
    }) {
        eprintln!(
            "{}",
            tr(
                "从配置移除的目录及其内容会保留在盘上。",
                "Directories removed from the settings and their contents will stay on disk."
            )
        );
    }
    Ok(approve(tr("保存配置？", "Save settings?"))?.then_some(false))
}
