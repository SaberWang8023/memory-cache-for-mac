use super::{DiskKind, LiveDisk, State, open_dir};
use crate::{
    config::Config,
    i18n::{color, tr},
    system::{App, VERSION},
};
use anyhow::{Context, Result, bail, ensure};
use std::{io, mem, os::fd::AsRawFd};

struct Space {
    total: u64,
    used: u64,
    available: u64,
}

impl Space {
    fn read(path: &str) -> Result<Self> {
        let file = open_dir(path)?;
        // statfs 由整数和定长数组构成，内核将统计写入调用方缓冲区。
        let mut stats: libc::statfs = unsafe { mem::zeroed() };
        if unsafe { libc::fstatfs(file.as_raw_fd(), &mut stats) } != 0 {
            return Err(io::Error::last_os_error()).context("Could not read volume capacity");
        }
        if !cfg!(test) {
            let name = stats
                .f_mntonname
                .iter()
                .map(|&c| c as u8)
                .take_while(|&c| c != 0);
            ensure!(
                name.eq(path.bytes()),
                "The queried directory is no longer the mount point"
            );
        }
        let unit = u64::from(stats.f_bsize);
        ensure!(unit > 0 && stats.f_blocks > 0, "Invalid volume capacity");
        Ok(Self {
            total: stats.f_blocks.saturating_mul(unit),
            used: stats
                .f_blocks
                .saturating_sub(stats.f_bfree)
                .saturating_mul(unit),
            available: stats.f_bavail.saturating_mul(unit),
        })
    }

    fn show(&self) {
        for (label, bytes) in [
            (tr("总量", "Total"), self.total),
            (tr("已用", "Used"), self.used),
            (tr("可用", "Available"), self.available),
        ] {
            println!("    {label} {}", display_bytes(bytes));
        }
        let percent = self.used as f64 / self.total as f64 * 100.0;
        println!("    {} {percent:.1}%", tr("使用率", "Usage"));
    }
}

fn display_bytes(bytes: u64) -> String {
    for (unit, factor) in [
        ("TiB", 1 << 40),
        ("GiB", 1 << 30),
        ("MiB", 1 << 20),
        ("KiB", 1 << 10),
    ] {
        if bytes >= factor {
            return format!("{:.1} {unit}", bytes as f64 / factor as f64);
        }
    }
    format!("{bytes} B")
}

fn flag(enabled: bool) -> &'static str {
    if enabled {
        tr("开启", "on")
    } else {
        tr("关闭", "off")
    }
}

fn badge(mark: &str, shade: u8) -> String {
    if color() {
        format!("\x1b[{shade}m{mark}\x1b[0m")
    } else {
        mark.into()
    }
}

fn issue(healthy: &mut bool, label: &str, message: impl std::fmt::Display) {
    *healthy = false;
    println!("{} {label} {message}", badge("!", 31));
}

impl App {
    pub(crate) fn status(&self, config: &Result<Config>) -> Result<()> {
        let mut healthy = true;
        println!("{} ramdisk {VERSION}", tr("程序版本", "Version"));
        if let Err(error) = self.check_deployment() {
            issue(
                &mut healthy,
                tr("部署异常", "Deployment issue"),
                format_args!("{error:#}"),
            );
        }

        let boot = self.boot_session();
        let mut disks = Vec::new();
        match boot {
            Ok(boot) => {
                let mut verified = true;
                for kind in DiskKind::ALL {
                    match self.current(kind, &boot) {
                        Ok(Some(state)) => {
                            self.status_disk(kind, &state, &mut healthy);
                            disks.push(LiveDisk { kind, state });
                        }
                        Ok(None) => {}
                        Err(error) => {
                            verified = false;
                            issue(
                                &mut healthy,
                                tr("运行状态异常", "Disk status issue"),
                                format_args!("{error:#}"),
                            );
                        }
                    }
                }
                if disks.len() > 1 {
                    issue(
                        &mut healthy,
                        tr("运行状态异常", "Disk status issue"),
                        tr(
                            "发现两块有运行记录的盘。请先人工核实盘的归属。",
                            "Two active disk records found. Verify disk ownership manually.",
                        ),
                    );
                } else if verified && disks.is_empty() {
                    if config
                        .as_ref()
                        .is_ok_and(|cfg| self.verify_stopped(cfg).is_ok())
                    {
                        println!("{} {}", badge("○", 90), tr("盘已停止", "Disk stopped"));
                    } else {
                        issue(
                            &mut healthy,
                            tr("挂载状态未知", "Mount status unknown"),
                            tr(
                                "缺少可核实的配置或运行记录。",
                                "Missing verifiable settings or runtime record.",
                            ),
                        );
                    }
                }
            }
            Err(error) => issue(
                &mut healthy,
                tr("无法核实开机会话", "Could not verify the boot session"),
                format_args!("{error:#}"),
            ),
        }

        match config {
            Ok(config) => {
                self.status_config(config, &disks, &mut healthy);
                self.status_service(config.kind, Some(true), &mut healthy);
                self.status_service(
                    if config.kind == DiskKind::Tmpfs {
                        DiskKind::Apfs
                    } else {
                        DiskKind::Tmpfs
                    },
                    Some(false),
                    &mut healthy,
                );
            }
            Err(error) => {
                issue(
                    &mut healthy,
                    tr("配置异常", "Configuration issue"),
                    format_args!("{error:#}"),
                );
                for kind in DiskKind::ALL {
                    self.status_service(kind, None, &mut healthy);
                }
            }
        }
        ensure!(
            healthy,
            "{}",
            tr(
                "健康检查发现异常。请核实上面的信息，必要时运行 ramdisk init 修复配置或部署。",
                "Health checks found issues. Review the details above and run 'ramdisk init' if configuration or deployment needs repair."
            )
        );
        Ok(())
    }

    fn status_disk(&self, kind: DiskKind, state: &State, healthy: &mut bool) {
        if let Some(device) = state.interrupted_device() {
            issue(
                healthy,
                tr("APFS 创建中断", "APFS creation interrupted"),
                format_args!(
                    "{device} ({} MiB). {}",
                    state.mib,
                    tr(
                        "请运行 ramdisk stop 安全清理。",
                        "Run 'ramdisk stop' to safely clean up."
                    )
                ),
            );
            return;
        }
        if kind == DiskKind::Apfs
            && let Err(error) = self.verify_apfs_image(state)
        {
            issue(
                healthy,
                tr("无法核实 APFS 映像", "Could not verify the APFS image"),
                format_args!("{error:#}"),
            );
        }
        if state.needs_initialization() {
            issue(
                healthy,
                tr("盘尚未完成初始化", "Disk initialization incomplete"),
                tr(
                    "运行 ramdisk start 补做。",
                    "Run 'ramdisk start' to finish.",
                ),
            );
        } else {
            println!(
                "{} {} {}",
                badge("●", 32),
                tr("正在运行", "Running"),
                kind.name()
            );
        }
        println!("    {} {}", tr("实际路径", "Mounted at"), state.path);
        println!("    {} {} MiB", tr("创建容量", "Created size"), state.mib);
        match Space::read(&state.path) {
            Ok(space) => space.show(),
            Err(error) => issue(
                healthy,
                tr("无法读取空间用量", "Could not read space usage"),
                format_args!("{error:#}"),
            ),
        }
        let spotlight = self
            .run(kind.run_as(), "/usr/bin/mdutil", &["-s", &state.path])
            .ok()
            .and_then(|report| {
                report.lines().find_map(|line| match line.trim() {
                    "Indexing enabled." => Some(true),
                    "Indexing disabled." | "Indexing and searching disabled." => Some(false),
                    _ => None,
                })
            });
        println!(
            "    {} {}",
            tr("实际 Spotlight 索引", "Spotlight indexing"),
            spotlight.map_or(tr("未知", "unknown"), flag)
        );
    }

    fn status_config(&self, config: &Config, disks: &[LiveDisk], healthy: &mut bool) {
        let disk = &config.disk;
        println!(
            "{} {}",
            tr("配置后端", "Configured backend"),
            config.kind.name()
        );
        println!("    {} {}", tr("配置路径", "Configured path"), disk.path);
        println!(
            "    {} {} ({} MiB)",
            tr("容量偏好", "Size preference"),
            disk.size,
            disk.mib
        );
        println!(
            "    {} {}",
            tr("自动启动", "Automatic startup"),
            flag(disk.auto_start)
        );
        println!(
            "    {} {}",
            tr("排除 Spotlight 的偏好", "Spotlight exclusion preference"),
            flag(disk.exclude_from_spotlight)
        );
        println!(
            "    {} {}",
            tr("日志级别", "Log level"),
            config.level.name()
        );
        if disk.directories.is_empty() {
            println!(
                "    {} {}",
                tr("预创建目录", "Directories"),
                tr("无", "none")
            );
        } else {
            println!("    {}", tr("预创建目录", "Directories"));
            for path in &disk.directories {
                println!("      {path}");
            }
        }
        if let Some(LiveDisk { kind, state }) = disks.first() {
            if *kind != config.kind {
                issue(
                    healthy,
                    tr(
                        "配置后端与运行盘不一致",
                        "Configured backend differs from the running disk",
                    ),
                    tr("请核实配置。", "Verify the configuration."),
                );
            } else {
                if state.path != disk.path || state.mib != disk.mib {
                    println!(
                        "{} {}",
                        badge("!", 33),
                        tr(
                            "路径或容量变化待下次创建生效。运行 ramdisk restart 会清空盘内数据。",
                            "Path or size changes are pending until the next creation. Running 'ramdisk restart' erases disk data."
                        )
                    );
                }
                if state.exclude_from_spotlight != disk.exclude_from_spotlight {
                    println!(
                        "{} {}",
                        badge("!", 33),
                        tr(
                            "Spotlight 偏好待下次创建生效。",
                            "The Spotlight preference will apply at the next creation."
                        )
                    );
                }
            }
        }
        if !disks.iter().any(|live| live.state.path == disk.path)
            && let Err(error) = self.check_mount(config.kind, &disk.path).and_then(|_| {
                for LiveDisk { state, .. } in disks {
                    state.check_new_mount_path(&disk.path)?;
                }
                self.available(&disk.path)
            })
        {
            issue(
                healthy,
                tr("配置路径不可用", "Configured path unavailable"),
                format_args!("{error:#}"),
            );
        }
    }

    fn status_service(&self, kind: DiskKind, configured: Option<bool>, healthy: &mut bool) {
        let status = (|| -> Result<Option<&str>> {
            let registration = self.registration(kind)?;
            let loaded = registration == crate::setup::ServiceState::Loaded;
            if configured == Some(false) {
                ensure!(
                    !loaded,
                    "{}",
                    tr("加载了配置以外的服务", "an unconfigured service is loaded")
                );
                return Ok(None);
            }
            if registration == crate::setup::ServiceState::Offline {
                return Ok(Some(tr("图形会话离线", "graphical session offline")));
            }
            if self.service_disabled(kind)? {
                return Ok(Some(if loaded {
                    tr("已加载，自启动已禁用", "loaded, automatic startup disabled")
                } else {
                    tr("已禁用", "disabled")
                }));
            }
            if loaded {
                return Ok(Some(tr("已加载", "loaded")));
            }
            let missing = tr("服务未加载", "service not loaded");
            if configured.is_none() {
                return Ok(Some(missing));
            }
            bail!("{missing}");
        })();
        let label = tr("服务", "Service");
        match status {
            Ok(Some(status)) => println!("{label} {} {status}", kind.name()),
            Ok(None) => {}
            Err(error) => issue(healthy, label, format_args!("{} {error:#}", kind.name())),
        }
    }
}
