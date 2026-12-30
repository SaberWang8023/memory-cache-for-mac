use crate::{disk::DiskKind, i18n::tr, system::App};
use anyhow::{Context, Result, bail, ensure};

use std::collections::HashSet;

pub const SCHEMA: &str = "1";

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
}
impl Level {
    pub const ALL: [Self; 4] = [Self::Error, Self::Warn, Self::Info, Self::Debug];
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|level| level.name() == text)
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Disk {
    pub auto_start: bool,
    pub size: String,
    pub directories: Vec<String>,
    pub exclude_from_spotlight: bool,
    pub path: String,
    pub mib: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub kind: DiskKind,
    pub disk: Disk,
    pub level: Level,
}

impl Config {
    pub fn switch_backend(&mut self, app: &App, kind: DiskKind) -> Result<()> {
        if kind != self.kind {
            self.disk.path = app.defaults(kind)?.disk.path;
            self.kind = kind;
        }
        Ok(())
    }
    pub fn arguments(&self) -> Vec<String> {
        let disk = &self.disk;
        let (key, path) = match self.kind {
            DiskKind::Tmpfs => ("--mount-point", disk.path.as_str()),
            DiskKind::Apfs => ("--name", disk.path.rsplit('/').next().unwrap_or_default()),
        };
        let mut args: Vec<String> = [
            "_auto",
            "--schema-version",
            SCHEMA,
            "--type",
            self.kind.name(),
            "--size",
            &disk.size,
            key,
            path,
            "--log-level",
            self.level.name(),
            "--exclude-from-spotlight",
            if disk.exclude_from_spotlight {
                "on"
            } else {
                "off"
            },
        ]
        .into_iter()
        .map(String::from)
        .collect();
        for dir in &disk.directories {
            args.extend(["--directory".to_owned(), dir.clone()]);
        }
        args
    }
}

pub(crate) fn size(value: &str, memory: u64) -> Result<u64> {
    if value == "auto" {
        return Ok(if memory <= 16 << 30 {
            512
        } else if memory <= 48 << 30 {
            1024
        } else {
            2048
        });
    }
    let err = tr(
        "容量应为 auto 或正整数加 M、G",
        "Use auto or a positive integer followed by M or G",
    );
    let (digits, factor) = if let Some(v) = value.strip_suffix(['m', 'M']) {
        (v, 1)
    } else if let Some(v) = value.strip_suffix(['g', 'G']) {
        (v, 1024)
    } else {
        bail!(err)
    };
    ensure!(
        !digits.is_empty()
            && digits.len() <= 12
            && !digits.starts_with('0')
            && digits.bytes().all(|b| b.is_ascii_digit()),
        err
    );
    Ok(digits.parse::<u64>()? * factor)
}

pub fn directory(base: &str, path: &str) -> Result<()> {
    relative(path)?;
    ensure!(
        base.len() + 1 + path.len() < 1024,
        tr("目录路径过长", "Directory path too long")
    );
    Ok(())
}

pub fn size_limits(kind: DiskKind, memory: u64) -> (u64, u64) {
    let minimum = if kind == DiskKind::Apfs { 9 } else { 1 };
    (minimum, memory / 2 / (1024 * 1024))
}

pub fn relative(path: &str) -> Result<()> {
    ensure!(
        path.split('/').all(|s| !s.trim().is_empty()
            && !matches!(s, "." | ".." | "~")
            && s.len() <= 255
            && !s.contains(|c: char| c.is_control() || c == ':')),
        "{} {path:?}",
        tr("无效的相对路径", "Invalid relative path")
    );
    Ok(())
}

#[derive(Debug)]
pub struct FutureSchema;
impl std::fmt::Display for FutureSchema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr(
            "服务配置版本不受支持，请使用匹配的新版程序",
            "Unsupported service schema. Use a newer ramdisk.",
        ))
    }
}
impl std::error::Error for FutureSchema {}

impl App {
    pub fn defaults(&self, kind: DiskKind) -> Result<Config> {
        let mut config = Config {
            kind,
            level: Level::Warn,
            disk: Disk {
                auto_start: true,
                size: "auto".into(),
                directories: vec![],
                exclude_from_spotlight: true,
                mib: 0,
                path: format!(
                    "{}/Ramdisk",
                    if kind == DiskKind::Tmpfs {
                        &self.home
                    } else {
                        &self.volumes
                    }
                ),
            },
        };
        self.validate(&mut config)?;
        Ok(config)
    }

    // 配置解码只做值校验。检查挂载点占用需持锁，且要排除当前盘本身。
    pub fn validate(&self, config: &mut Config) -> Result<()> {
        let disk = &mut config.disk;
        let base = match config.kind {
            DiskKind::Tmpfs => {
                ensure!(
                    self.tmpfs,
                    tr("系统不支持 tmpfs", "This system does not support tmpfs")
                );
                if let Some(relative) = disk.path.strip_prefix("~/") {
                    disk.path = format!("{}/{relative}", self.home);
                }
                &self.home
            }
            DiskKind::Apfs => &self.volumes,
        };
        config.kind.relative_mount(base, &disk.path)?;
        let mut seen = HashSet::new();
        for dir in &disk.directories {
            directory(&disk.path, dir)?;
            ensure!(
                seen.insert(dir),
                "{} {dir:?}",
                tr("目录重复", "Duplicate directory")
            );
        }
        let memory = self.physical_memory()?;
        ensure!(
            memory > 0,
            tr("无法获取物理内存容量", "Cannot determine physical memory")
        );
        disk.mib = size(&disk.size, memory)?;
        let (minimum, limit) = size_limits(config.kind, memory);
        ensure!(
            disk.mib <= limit,
            "{} ({limit} MiB)",
            tr(
                "容量超过物理内存的 50%",
                "Size exceeds 50% of physical memory"
            )
        );
        ensure!(
            disk.mib >= minimum,
            tr("APFS 容量至少为 9 MiB", "APFS requires at least 9 MiB")
        );
        // 目录既需序列化成 XML，又必须能装入 launchd 的单次 exec 参数。
        let bytes: usize = config
            .arguments()
            .iter()
            .map(|a| a.len() + 1 + std::mem::size_of::<usize>())
            .sum();
        ensure!(
            bytes <= 128 * 1024,
            tr("服务启动参数过长", "Service arguments are too long")
        );
        Ok(())
    }

    pub fn parse_arguments(&self, args: &[&str], auto_start: bool) -> Result<Config> {
        let invalid = tr("无效的服务配置参数", "Invalid service arguments");
        let [
            "_auto",
            "--schema-version",
            schema,
            "--type",
            kind,
            rest @ ..,
        ] = args
        else {
            if matches!(args,["_auto","--schema-version",v,..] if *v!=SCHEMA) {
                return Err(FutureSchema.into());
            }
            bail!(invalid)
        };
        if *schema != SCHEMA {
            return Err(FutureSchema.into());
        }
        let kind = DiskKind::ALL
            .into_iter()
            .find(|k| k.name() == *kind)
            .context(invalid)?;
        let mut cfg = self.defaults(kind)?;
        cfg.disk.auto_start = auto_start;
        let mut seen = HashSet::new();
        for pair in rest.chunks(2) {
            let [key, value] = pair else { bail!(invalid) };
            ensure!(*key == "--directory" || seen.insert(*key), invalid);
            match *key {
                "--size" => cfg.disk.size = (*value).into(),
                "--mount-point" if kind == DiskKind::Tmpfs => cfg.disk.path = (*value).into(),
                "--name" if kind == DiskKind::Apfs => {
                    cfg.disk.path = format!("{}/{value}", self.volumes)
                }
                "--directory" => cfg.disk.directories.push((*value).to_owned()),
                "--log-level" => {
                    cfg.level = Level::parse(value).context(invalid)?;
                }
                "--exclude-from-spotlight" => {
                    cfg.disk.exclude_from_spotlight = match *value {
                        "on" => true,
                        "off" => false,
                        _ => bail!(invalid),
                    }
                }
                _ => bail!(invalid),
            }
        }
        ensure!(
            seen.contains("--size") && (seen.contains("--mount-point") || seen.contains("--name")),
            invalid
        );
        self.validate(&mut cfg)?;
        Ok(cfg)
    }

    pub fn raw_service(&self) -> Result<Option<(DiskKind, Vec<u8>)>> {
        let mut found = None;
        for kind in DiskKind::ALL {
            let Some(bytes) = self.read_definition(kind)? else {
                continue;
            };
            ensure!(
                found.is_none(),
                tr(
                    "检测到多个服务定义，拒绝接管",
                    "Multiple service definitions found. Refusing to take over."
                )
            );
            found = Some((kind, bytes));
        }
        Ok(found)
    }

    pub fn parse_service(&self, kind: DiskKind, bytes: &[u8]) -> Result<Config> {
        let error = tr(
            "服务配置损坏或与安装不匹配",
            "Invalid or mismatched service definition",
        );
        let plist: plist::Value = plist::from_bytes(bytes).context(error)?;
        let dict = plist.as_dictionary().context(error)?;
        let args = dict
            .get("ProgramArguments")
            .and_then(|v| v.as_array())
            .context(error)?
            .iter()
            .map(|v| v.as_string().context(error))
            .collect::<Result<Vec<_>>>()?;
        let (exe, args) = args.split_first().context(error)?;
        ensure!(*exe == self.binary(), error);
        let auto = dict
            .get("RunAtLoad")
            .and_then(|v| v.as_boolean())
            .context(error)?;
        let cfg = self.parse_arguments(args, auto)?;
        ensure!(cfg.kind == kind, error);
        let expected: plist::Value = plist::from_bytes(&self.service_xml(&cfg)?)?;
        // launchd 的执行目标、日志和所有其他字段都只能由程序生成。
        let mut actual = dict.clone();
        actual.remove("ProgramArguments");
        let mut known = expected.into_dictionary().context(error)?;
        known.remove("ProgramArguments");
        ensure!(actual == known, error);
        Ok(cfg)
    }

    pub fn load(&self) -> Result<Config> {
        let (kind, data) = self.raw_service()?.context(tr(
            "缺少服务配置，请执行 ramdisk init",
            "Missing service configuration. Run ramdisk init.",
        ))?;
        self.parse_service(kind, &data)
    }
}
