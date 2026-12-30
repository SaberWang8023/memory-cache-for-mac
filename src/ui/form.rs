use super::{capacity, input, on_off, require_terminal, select};
use crate::{
    config::{Config, Level, directory, size, size_limits},
    disk::DiskKind,
    i18n::tr,
    system::App,
};
use anyhow::{Result, ensure};

pub fn edit(app: &App, base: &Config, fresh: bool, running: bool) -> Result<Option<Config>> {
    require_terminal()?;
    let mut config = base.clone();
    if fresh {
        if app.tmpfs && !choose_backend(app, &mut config)? {
            return Ok(None);
        }
        if !choose_size(app, &mut config)? {
            return Ok(None);
        }
        choose_path(app, &mut config)?;
        if select(
            tr("配置高级选项？", "Configure advanced settings?"),
            &[tr("跳过", "Skip"), tr("高级选项", "Advanced settings")],
            0,
        )? == Some(1)
        {
            edit_advanced(&mut config)?;
        }
        app.validate(&mut config)?;
        return Ok(Some(config));
    }

    let heading = if running {
        tr(
            "编辑配置（内存盘运行中）",
            "Edit settings (RAM disk running)",
        )
    } else {
        tr("编辑配置", "Edit settings")
    };
    let can_switch = app.tmpfs || config.kind == DiskKind::Tmpfs;
    loop {
        let mut labels = vec![
            format!("{} · {}", tr("容量", "Capacity"), capacity(&config)),
            format!("{} · {}", path_label(config.kind), display_path(&config)),
            tr("高级选项", "Advanced settings").to_owned(),
            tr("恢复默认值", "Restore defaults").to_owned(),
            tr("保存", "Save").to_owned(),
            tr("取消", "Cancel").to_owned(),
        ];
        if can_switch {
            labels.insert(
                3,
                format!("{} · {}", tr("文件系统", "File system"), config.kind.name()),
            );
        }
        let Some(index) = select(heading, &labels, 0)? else {
            return Ok(None);
        };
        let restore = if can_switch { 4 } else { 3 };
        match index {
            0 => {
                choose_size(app, &mut config)?;
            }
            1 => choose_path(app, &mut config)?,
            2 => edit_advanced(&mut config)?,
            3 if can_switch => {
                choose_backend(app, &mut config)?;
            }
            n if n == restore => config = app.defaults(config.kind)?,
            n if n == restore + 1 => match app.validate(&mut config) {
                Ok(()) => return Ok(Some(config)),
                Err(err) => eprintln!("{err:#}"),
            },
            _ => return Ok(None),
        }
    }
}

fn choose_backend(app: &App, config: &mut Config) -> Result<bool> {
    let kinds: &[DiskKind] = if app.tmpfs {
        &DiskKind::ALL
    } else {
        &[DiskKind::Apfs]
    };
    let labels: Vec<_> = kinds.iter().map(|kind| kind.name()).collect();
    let default = kinds
        .iter()
        .position(|kind| *kind == config.kind)
        .unwrap_or(0);
    let Some(index) = select(tr("文件系统", "File system"), &labels, default)? else {
        return Ok(false);
    };
    let kind = kinds[index];
    config.switch_backend(app, kind)?;
    Ok(true)
}

fn choose_size(app: &App, config: &mut Config) -> Result<bool> {
    let memory = app.physical_memory()?;
    let (minimum, limit) = size_limits(config.kind, memory);
    let presets = [
        (
            "auto",
            format!("{} ({} MiB)", tr("自动", "Auto"), size("auto", memory)?),
        ),
        ("512M", "512 MiB".to_owned()),
        ("1G", "1 GiB".to_owned()),
        ("2G", "2 GiB".to_owned()),
        ("4G", "4 GiB".to_owned()),
        ("8G", "8 GiB".to_owned()),
    ];
    let mut values = Vec::new();
    let mut labels = Vec::new();
    for (value, label) in presets {
        if (minimum..=limit).contains(&size(value, memory)?) {
            values.push(value);
            labels.push(label);
        }
    }
    let current = values
        .iter()
        .position(|value| value.eq_ignore_ascii_case(&config.disk.size));
    let custom = labels.len();
    labels.push(tr("自定义", "Custom").to_owned());
    let heading = tr("内存盘容量", "RAM disk capacity");
    loop {
        let Some(index) = select(heading, &labels, current.unwrap_or(custom))? else {
            return Ok(false);
        };
        if let Some(value) = values.get(index) {
            if Some(index) != current {
                config.disk.size = (*value).to_owned();
            }
            config.disk.mib = size(&config.disk.size, memory)?;
            return Ok(true);
        }
        let default = current.is_none().then_some(config.disk.size.as_str());
        let valid_range = tr("允许的容量范围", "Allowed capacity range");
        eprintln!("{valid_range} {minimum}–{limit} MiB");
        let value = input(
            tr(
                "输入容量（如 768M 或 3G）",
                "Enter a size such as 768M or 3G",
            ),
            default,
        )?;
        if value.is_empty() {
            continue;
        }
        match size(&value, memory) {
            Ok(mib) if (minimum..=limit).contains(&mib) => {
                config.disk.size = value;
                config.disk.mib = mib;
                return Ok(true);
            }
            Ok(_) => eprintln!(
                "{}",
                tr(
                    "容量超出允许范围。",
                    "Capacity is outside the allowed range."
                )
            ),
            Err(err) => eprintln!("{err:#}"),
        }
    }
}

fn path_label(kind: DiskKind) -> &'static str {
    match kind {
        DiskKind::Tmpfs => tr("挂载目录", "Mount directory"),
        DiskKind::Apfs => tr("卷名", "Volume name"),
    }
}

fn display_path(config: &Config) -> &str {
    match config.kind {
        DiskKind::Tmpfs => &config.disk.path,
        DiskKind::Apfs => config.disk.path.rsplit('/').next().unwrap_or_default(),
    }
}

fn choose_path(app: &App, config: &mut Config) -> Result<()> {
    let base = if config.kind == DiskKind::Tmpfs {
        &app.home
    } else {
        &app.volumes
    };
    loop {
        let value = input(path_label(config.kind), Some(display_path(config)))?;
        let path = match config.kind {
            DiskKind::Tmpfs => match value.strip_prefix("~/") {
                Some(rel) => format!("{base}/{rel}"),
                None => value,
            },
            DiskKind::Apfs => format!("{base}/{value}"),
        };
        match config.kind.relative_mount(base, &path) {
            Ok(_) => {
                config.disk.path = path;
                return Ok(());
            }
            Err(err) => eprintln!("{err:#}"),
        }
    }
}

fn toggle(label: &str, value: &mut bool) -> Result<()> {
    if let Some(index) = select(label, &[on_off(true), on_off(false)], usize::from(!*value))? {
        *value = index == 0;
    }
    Ok(())
}

fn edit_advanced(config: &mut Config) -> Result<()> {
    let automatic = tr("自动启动", "Automatic startup");
    let spotlight = tr("排除 Spotlight 索引", "Exclude from Spotlight indexing");
    let directories = tr("预建目录", "Directories to create");
    let log_level = tr("日志级别", "Log level");
    loop {
        let labels = [
            format!("{automatic} · {}", on_off(config.disk.auto_start)),
            format!(
                "{spotlight} · {}",
                on_off(config.disk.exclude_from_spotlight)
            ),
            format!("{directories} · {}", config.disk.directories.len()),
            format!("{log_level} · {}", config.level.name()),
            tr("返回", "Back").to_owned(),
        ];
        match select(tr("高级选项", "Advanced settings"), &labels, 4)? {
            Some(0) => toggle(automatic, &mut config.disk.auto_start)?,
            Some(1) => toggle(spotlight, &mut config.disk.exclude_from_spotlight)?,
            Some(2) => edit_directories(config)?,
            Some(3) => {
                let levels = Level::ALL;
                let current = levels
                    .iter()
                    .position(|level| *level == config.level)
                    .unwrap_or(1);
                if let Some(index) = select(log_level, &levels.map(Level::name), current)? {
                    config.level = levels[index];
                }
            }
            _ => return Ok(()),
        }
    }
}

fn directory_input(dirs: &[String], path: &str, index: Option<usize>) -> Result<Option<String>> {
    let label = tr(
        "输入盘内相对路径",
        "Enter a relative path within the RAM disk",
    );
    loop {
        let value = input(label, index.map(|index| dirs[index].as_str()))?;
        if value.is_empty() {
            return Ok(None);
        }
        let validate = || -> Result<()> {
            directory(path, &value)?;
            ensure!(
                !dirs
                    .iter()
                    .enumerate()
                    .any(|(i, current)| Some(i) != index && current == &value),
                tr("目录已在列表中。", "The directory is already in the list.")
            );
            Ok(())
        };
        match validate() {
            Ok(()) => return Ok(Some(value)),
            Err(err) => eprintln!("{err:#}"),
        }
    }
}

fn edit_directories(config: &mut Config) -> Result<()> {
    let dirs = &mut config.disk.directories;
    loop {
        let mut labels: Vec<_> = dirs.iter().map(String::as_str).collect();
        labels.push(tr("添加目录", "Add directory"));
        if !dirs.is_empty() {
            labels.push(tr("清空列表", "Clear the list"));
        }
        labels.push(tr("返回", "Back"));
        let Some(index) = select(
            tr("预建目录", "Directories to create"),
            &labels,
            labels.len() - 1,
        )?
        else {
            return Ok(());
        };
        let count = dirs.len();
        match index {
            i if i < count => {
                eprintln!("{} {}", tr("目录", "Directory"), dirs[i]);
                let actions = [
                    tr("编辑", "Edit"),
                    tr("从列表移除", "Remove from the list"),
                    tr("返回", "Back"),
                ];
                match select(tr("编辑预建目录", "Edit directory entry"), &actions, 2)? {
                    Some(0) => {
                        if let Some(value) = directory_input(dirs, &config.disk.path, Some(i))? {
                            dirs[i] = value;
                        }
                    }
                    Some(1) => {
                        dirs.remove(i);
                    }
                    _ => {}
                }
            }
            i if i == count => {
                if let Some(value) = directory_input(dirs, &config.disk.path, None)? {
                    dirs.push(value);
                }
            }
            i if i == count + 1 && count > 0 => dirs.clear(),
            _ => return Ok(()),
        }
    }
}
