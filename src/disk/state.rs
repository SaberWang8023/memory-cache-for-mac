use super::{DiskKind, MountCheck, apfs::valid_device};
use crate::{
    config::{Disk, directory},
    i18n::tr,
    system::{App, atomic_state, exists, protected_file, read, read_user},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

const SCHEMA_VERSION: u64 = 1;
const RECORD_LIMIT: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StateRecord {
    schema_version: u64,
    kind: String,
    boot: String,
    path: String,
    device: String,
    id: String,
    mib: u64,
    pending: bool,
    exclude_from_spotlight: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    raw_inode: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    directories: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mount_point_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum DiskPhase {
    UnverifiedTmpfs,
    // 卷 UUID 尚未建立时，用本次开机的设备节点区分被复用的编号。
    Attached { inode: u64 },
    Initializing { identity: String },
    Ready { identity: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub(super) boot: String,
    pub path: String,
    pub(super) device: String,
    pub mib: u64,
    pub(super) phase: DiskPhase,
    pub(super) directories: Option<Vec<String>>,
    pub exclude_from_spotlight: bool,
    pub(super) mount_point_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveDisk {
    pub kind: DiskKind,
    pub state: State,
}

impl StateRecord {
    fn decode(self, kind: DiskKind) -> Result<State> {
        let device_matches = match kind {
            DiskKind::Tmpfs => self.device.is_empty(),
            DiskKind::Apfs => valid_device(&self.device) && self.mount_point_id.is_none(),
        };
        ensure!(
            self.schema_version == SCHEMA_VERSION
                && self.kind == kind.name()
                && !self.boot.is_empty()
                && self.mib > 0
                && self.mib < (1 << 52)
                && device_matches
                && self.pending == self.directories.is_some(),
            "Invalid disk state record"
        );
        let phase = match (kind, self.raw_inode, self.pending, self.id.is_empty()) {
            (DiskKind::Tmpfs, None, true, true) => DiskPhase::UnverifiedTmpfs,
            (DiskKind::Apfs, Some(inode), true, true) => DiskPhase::Attached { inode },
            (_, None, true, false) => DiskPhase::Initializing { identity: self.id },
            (_, None, false, false) => DiskPhase::Ready { identity: self.id },
            _ => bail!("Invalid disk initialization state"),
        };
        if let Some(paths) = &self.directories {
            for path in paths {
                directory(&self.path, path)?;
            }
        }
        Ok(State {
            boot: self.boot,
            path: self.path,
            device: self.device,
            mib: self.mib,
            phase,
            directories: self.directories,
            exclude_from_spotlight: self.exclude_from_spotlight,
            mount_point_id: self.mount_point_id,
        })
    }
}

impl State {
    pub(super) fn pending(disk: &Disk, boot: &str, device: String, phase: DiskPhase) -> Self {
        Self {
            boot: boot.into(),
            path: disk.path.clone(),
            device,
            mib: disk.mib,
            phase,
            directories: Some(disk.directories.clone()),
            exclude_from_spotlight: disk.exclude_from_spotlight,
            mount_point_id: None,
        }
    }

    pub(crate) fn backup(&self, kind: DiskKind) -> Result<plist::Value> {
        Ok(plist::to_value(&self.record(kind))?)
    }

    fn record(&self, kind: DiskKind) -> StateRecord {
        let (id, pending, raw_inode) = match &self.phase {
            DiskPhase::UnverifiedTmpfs => (String::new(), true, None),
            DiskPhase::Attached { inode } => (String::new(), true, Some(*inode)),
            DiskPhase::Initializing { identity } => (identity.clone(), true, None),
            DiskPhase::Ready { identity } => (identity.clone(), false, None),
        };
        StateRecord {
            schema_version: SCHEMA_VERSION,
            kind: kind.name().into(),
            boot: self.boot.clone(),
            path: self.path.clone(),
            device: self.device.clone(),
            mib: self.mib,
            id,
            pending,
            raw_inode,
            directories: self.directories.clone(),
            exclude_from_spotlight: self.exclude_from_spotlight,
            mount_point_id: self.mount_point_id.clone(),
        }
    }

    pub(super) fn identity(&self) -> Result<&str> {
        match &self.phase {
            DiskPhase::Initializing { identity } | DiskPhase::Ready { identity } => Ok(identity),
            _ => bail!("No verified mount identity at {}", self.path),
        }
    }

    pub(super) fn raw_inode(&self) -> Option<u64> {
        match self.phase {
            DiskPhase::Attached { inode } => Some(inode),
            _ => None,
        }
    }

    pub fn needs_initialization(&self) -> bool {
        matches!(self.phase, DiskPhase::Initializing { .. })
    }

    pub fn interrupted_device(&self) -> Option<&str> {
        self.raw_inode().map(|_| self.device.as_str())
    }

    pub fn target(&self) -> &str {
        self.interrupted_device().unwrap_or(&self.path)
    }
}

impl DiskKind {
    pub fn state_file(self, base: &str) -> String {
        match self {
            Self::Tmpfs => format!("{base}/tmpfs.state.plist"),
            Self::Apfs => format!("{base}/user/apfs.state.plist"),
        }
    }
}

impl App {
    pub fn state_path(&self, kind: DiskKind) -> String {
        kind.state_file(&self.base)
    }

    // 记录缺失不能证明挂载点已释放。只探测已配置的位置，不接管来源不明的盘。
    pub fn verify_stopped(&self, config: &crate::config::Config) -> Result<()> {
        let path = &config.disk.path;
        ensure!(
            self.mounted(path)?.is_none(),
            "{} {path}",
            tr(
                "缺少可信的运行记录，但配置路径仍有挂载。请先核实设备身份。",
                "No verified record for the mount at this path. Check its identity before continuing."
            )
        );
        Ok(())
    }

    pub fn live(&self, boot: &str) -> Result<Option<LiveDisk>> {
        let tmpfs = self.current(DiskKind::Tmpfs, boot)?;
        let apfs = self.current(DiskKind::Apfs, boot)?;
        ensure!(
            tmpfs.is_none() || apfs.is_none(),
            "{}",
            tr(
                "发现两块有运行记录的盘。请先人工核实盘的归属。",
                "Two active disk records found. Verify disk ownership manually."
            )
        );
        if tmpfs.is_none()
            && apfs.is_none()
            && let Ok(config) = self.load()
        {
            self.verify_stopped(&config)?;
        }
        Ok(tmpfs
            .map(|state| LiveDisk {
                kind: DiskKind::Tmpfs,
                state,
            })
            .or_else(|| {
                apfs.map(|state| LiveDisk {
                    kind: DiskKind::Apfs,
                    state,
                })
            }))
    }

    pub fn current(&self, kind: DiskKind, boot: &str) -> Result<Option<State>> {
        self.current_for(kind, boot, MountCheck::Normal)
    }

    pub(super) fn current_for(
        &self,
        kind: DiskKind,
        boot: &str,
        check: MountCheck,
    ) -> Result<Option<State>> {
        self.read_current(kind, boot, check).with_context(|| {
            format!(
                "{} {}",
                tr("无法核实盘的状态", "Could not verify the status of"),
                kind.name()
            )
        })
    }

    fn read_current(&self, kind: DiskKind, boot: &str, check: MountCheck) -> Result<Option<State>> {
        let file = self.state_path(kind);
        if !exists(&file)? {
            return Ok(None);
        }
        let bytes = if kind == DiskKind::Tmpfs {
            protected_file(&file)?;
            read(&file, RECORD_LIMIT)?
        } else {
            read_user(&file, RECORD_LIMIT, self.uid)?
        };
        let record: StateRecord =
            plist::from_bytes(&bytes).context("Failed to parse the disk state file")?;
        let state = record.decode(kind)?;
        if state.boot != boot {
            return Ok(None);
        }
        if let Some(inode) = state.raw_inode() {
            kind.relative_mount(&self.volumes, &state.path)?;
            let Some(actual) = self.device_inode(&state.device)? else {
                return Ok(None);
            };
            ensure!(
                inode == actual,
                "Cannot proceed because device {} has changed",
                state.device
            );
            return Ok(Some(state));
        }
        self.check_mount(kind, &state.path)?;
        if self.mounted(&state.path)?.is_none() {
            ensure!(
                kind != DiskKind::Apfs || self.device_inode(&state.device)?.is_none(),
                "The volume is offline, but device {} is still present. Verify the device or restart your Mac before continuing.",
                state.device
            );
            return Ok(None);
        }
        ensure!(
            state.phase != DiskPhase::UnverifiedTmpfs,
            "Unverified tmpfs mount at {}. Inspect it manually or back up your data and restart your Mac.",
            state.path
        );
        self.verify_identity(kind, &state, check)?;
        Ok(Some(state))
    }

    pub(super) fn record(&self, kind: DiskKind, state: &State) -> Result<()> {
        let stage = match state.phase {
            DiskPhase::UnverifiedTmpfs => "record mount intent",
            DiskPhase::Attached { .. } => "record attachment",
            DiskPhase::Initializing { .. } => "record initializing",
            DiskPhase::Ready { .. } => "record ready",
        };
        self.timed(stage, || {
            let path = self.state_path(kind);
            let mut data = Vec::new();
            plist::to_writer_binary(&mut data, &state.record(kind))?;
            ensure!(
                data.len() as u64 <= RECORD_LIMIT,
                "Disk state file exceeds 1 MiB"
            );
            if kind == DiskKind::Apfs && self.admin {
                self.write(kind.run_as(), &path, &data, 0o644)
            } else {
                atomic_state(&path, &data)
            }
        })
    }
}
