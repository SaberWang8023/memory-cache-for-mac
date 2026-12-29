use crate::disk::DiskKind;
use crate::system::{App, atomic_batch, confirm, elevate, protected_file, read};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{env, fs, io::Write, process::Command};

const TEMPLATE: &str = include_str!("../config/config.example.toml");
// APFS 至少需要 8 MiB，整 MiB 配置还要为 GPT 和分区对齐留出空间。
const MIN_APFS_MIB: u64 = 9;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, PartialOrd)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disk {
    pub enabled: bool,
    pub auto_start: bool,
    pub size: String,
    pub directories: Vec<String>,
    pub exclude_from_spotlight: bool,
    pub mount_point: Option<String>,
    pub volume_name: Option<String>,
    #[serde(skip)]
    pub path: String,
    #[serde(skip)]
    pub mib: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    log_level: Level,
    tmpfs: Disk,
    apfs: Disk,
}

pub struct Config {
    pub level: Level,
    tmpfs: Disk,
    apfs: Disk,
    pub limit: u64,
}

impl Config {
    pub fn disk(&self, kind: DiskKind) -> &Disk {
        match kind {
            DiskKind::Tmpfs => &self.tmpfs,
            DiskKind::Apfs => &self.apfs,
        }
    }
}

pub fn capacity(total: u64, limit: u64) -> Result<()> {
    ensure!(
        total <= limit,
        "The combined RAM disk size of {total} MiB exceeds the limit of 50% of physical memory ({limit} MiB)"
    );
    Ok(())
}

fn size(value: &str, memory: u64) -> Result<u64> {
    if value == "auto" {
        return Ok(if memory <= 16 << 30 {
            512
        } else if memory <= 48 << 30 {
            1024
        } else {
            2048
        });
    }
    let (digits, factor) = if let Some(v) = value.strip_suffix(['m', 'M']) {
        (v, 1)
    } else if let Some(v) = value.strip_suffix(['g', 'G']) {
        (v, 1024)
    } else {
        bail!("Use 'auto' or a positive integer followed by M or G")
    };
    ensure!(
        !digits.is_empty()
            && digits.len() <= 12
            && !digits.starts_with('0')
            && digits.bytes().all(|b| b.is_ascii_digit()),
        "Expected a positive integer of up to 12 digits with no leading zeros"
    );
    Ok(digits.parse::<u64>()? * factor)
}

pub fn relative(path: &str) -> Result<()> {
    ensure!(
        path.split('/').all(|s| !s.trim().is_empty()
            && !matches!(s, "." | ".." | "~")
            && s.len() <= 255
            && !s.contains(|c: char| c.is_control() || c == ':')),
        "Invalid relative path: {path:?}"
    );
    Ok(())
}

impl Input {
    fn decode(raw: &[u8], template: &str) -> Result<Self> {
        let mut defaults: toml::Table = toml::from_str(template)?;
        // 未修改的配置与内置模板相同，只需解析一次。
        if !raw.is_empty() && raw != template.as_bytes() {
            let input: toml::Table =
                toml::from_str(std::str::from_utf8(raw)?).context("Invalid TOML syntax")?;
            for (key, value) in input {
                match (defaults.get_mut(&key), value) {
                    (Some(toml::Value::Table(table)), toml::Value::Table(fields)) => {
                        table.extend(fields);
                    }
                    (_, value) => {
                        defaults.insert(key, value);
                    }
                }
            }
        }
        defaults
            .try_into()
            .context("Invalid configuration field or value type")
    }

    fn resolve(
        self,
        supports_tmpfs: bool,
        home: &str,
        volumes: &str,
        memory: u64,
    ) -> Result<Config> {
        let (mut tmpfs, mut apfs) = (self.tmpfs, self.apfs);
        ensure!(
            tmpfs.volume_name.is_none() && apfs.mount_point.is_none(),
            "Use mount_point for tmpfs and volume_name for apfs"
        );
        ensure!(
            supports_tmpfs || !tmpfs.enabled,
            "Enabling tmpfs requires mount_tmpfs"
        );
        ensure!(
            memory > 0,
            "Could not determine the amount of physical memory"
        );
        let limit = memory / 2 / (1024 * 1024);
        let mut total = 0;
        for (kind, disk, base) in [
            (DiskKind::Tmpfs, &mut tmpfs, home),
            (DiskKind::Apfs, &mut apfs, volumes),
        ] {
            let name = kind.name();
            disk.path = if kind == DiskKind::Tmpfs {
                let path = disk.mount_point.as_deref().context("Missing mount_point")?;
                if let Some(rel) = path.strip_prefix("~/") {
                    format!("{}/{rel}", home)
                } else {
                    path.into()
                }
            } else {
                let vol = disk.volume_name.as_deref().context("Missing volume_name")?;
                format!("{}/{vol}", volumes)
            };
            kind.relative_mount(base, &disk.path)?;
            for dir in &disk.directories {
                relative(dir).with_context(|| format!("Invalid entry in {name}.directories"))?;
                ensure!(
                    disk.path.len() + 1 + dir.len() < 1024,
                    "Directory path is too long"
                );
            }
            disk.mib = size(&disk.size, memory)
                .with_context(|| format!("Invalid value for {name}.size"))?;
            if disk.enabled {
                ensure!(
                    kind != DiskKind::Apfs || disk.mib >= MIN_APFS_MIB,
                    "apfs.size must be at least {MIN_APFS_MIB} MiB to accommodate the GUID partition table"
                );
                total += disk.mib;
            }
        }
        capacity(total, limit)?;
        Ok(Config {
            tmpfs,
            apfs,
            level: self.log_level,
            limit,
        })
    }
}

impl App {
    pub fn template(&self) -> String {
        if self.tmpfs {
            TEMPLATE.into()
        } else {
            TEMPLATE
                .replace("[tmpfs]\nenabled = true", "[tmpfs]\nenabled = false")
                .replace("[apfs]\nenabled = false", "[apfs]\nenabled = true")
        }
    }

    pub fn parse(&self, raw: &[u8]) -> Result<Config> {
        let input = Input::decode(raw, &self.template())?;
        let memory = self.physical_memory()?;
        input.resolve(self.tmpfs, &self.home, &self.volumes, memory)
    }

    pub fn validate(&self, raw: &[u8]) -> Result<Config> {
        let config = self.parse(raw)?;
        for kind in DiskKind::ALL {
            let disk = config.disk(kind);
            if disk.enabled {
                self.check_mount(kind, &disk.path)?;
            }
        }
        Ok(config)
    }

    pub fn config_path(&self) -> String {
        format!("{}/config.toml", self.base)
    }

    pub fn raw(&self) -> Result<Vec<u8>> {
        let path = self.config_path();
        protected_file(&path)?;
        read(&path, 1024 * 1024)
    }

    pub fn load(&self) -> Result<Config> {
        self.parse(&self.raw()?)
    }

    pub fn save(&self, expected: &str, data: &[u8]) -> Result<()> {
        ensure!(
            self.admin,
            "Saving the configuration requires administrator privileges"
        );
        let _lock = self.lock()?;
        let old = self.raw()?;
        ensure!(
            digest(&old) == expected,
            "Another process changed the configuration. Your changes were not saved."
        );
        ensure!(
            data.len() <= 1024 * 1024,
            "The configuration file exceeds 1 MiB"
        );
        self.validate(data)?;
        let suffix = if self.parse(&old).is_ok() {
            "bak"
        } else {
            "invalid"
        };
        let path = self.config_path();
        atomic_batch(
            &[
                (&format!("{path}.{suffix}"), &old, 0o644),
                (&path, data, 0o644),
            ],
            || {},
        )?;
        println!("Saved the configuration to {path}. Running disks are unchanged.");
        Ok(())
    }

    pub fn edit(&self, reset: bool) -> Result<()> {
        ensure!(!self.admin, "Run 'ramdisk config' as a regular user");
        let old = self.raw()?;
        let data = if reset {
            confirm("This will restore the default configuration.")?;
            self.template().into_bytes()
        } else {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("config.toml");
            fs::File::create(&path)?.write_all(&old)?;
            let editor = env::var("EDITOR").unwrap_or_else(|_| "nano".into());
            loop {
                let mut args = editor.split_whitespace();
                let status = Command::new(args.next().context("EDITOR cannot be empty")?)
                    .args(args)
                    .arg(&path)
                    .status()?;
                ensure!(status.success(), "The editor exited with an error");
                let bytes = read(&path, 1024 * 1024)?;
                if bytes == old {
                    return Ok(());
                }
                match self.validate(&bytes) {
                    Ok(_) => break bytes,
                    Err(e) => {
                        eprintln!("Invalid configuration: {e:#}");
                        confirm("Continue editing?")?;
                    }
                }
            }
        };
        elevate(&self.binary(), &["_save", &digest(&old)], Some(&data))
    }
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
