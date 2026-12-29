use super::{DiskKind, MountCheck, apfs::valid_device};
use crate::system::{App, atomic_state, exists, protected_file, read, read_user};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

// TOML 保留原字段，只有读写记录时才处理字段组合。
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StateRecord {
    boot: String,
    path: String,
    device: String,
    id: String,
    mib: u64,
    pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    raw_inode: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum DiskPhase {
    UnverifiedTmpfs,
    // 尚无卷 UUID 时，用本次开机的 devfs 节点区分被复用的设备编号。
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
}

impl StateRecord {
    fn decode(self, kind: DiskKind) -> Result<State> {
        let device_matches = match kind {
            DiskKind::Tmpfs => self.device.is_empty(),
            DiskKind::Apfs => valid_device(&self.device),
        };
        ensure!(
            self.mib > 0 && self.mib < (1 << 52) && device_matches,
            "Invalid disk state record"
        );
        let phase = match (kind, self.raw_inode, self.pending, self.id.is_empty()) {
            (DiskKind::Tmpfs, None, true, true) => DiskPhase::UnverifiedTmpfs,
            (DiskKind::Apfs, Some(inode), true, true) => DiskPhase::Attached { inode },
            (_, None, true, false) => DiskPhase::Initializing { identity: self.id },
            (_, None, false, false) => DiskPhase::Ready { identity: self.id },
            _ => bail!("Invalid disk initialization state"),
        };
        Ok(State {
            boot: self.boot,
            path: self.path,
            device: self.device,
            mib: self.mib,
            phase,
        })
    }
}

impl State {
    fn record(&self) -> StateRecord {
        let (id, pending, raw_inode) = match &self.phase {
            DiskPhase::UnverifiedTmpfs => (String::new(), true, None),
            DiskPhase::Attached { inode } => (String::new(), true, Some(*inode)),
            DiskPhase::Initializing { identity } => (identity.clone(), true, None),
            DiskPhase::Ready { identity } => (identity.clone(), false, None),
        };
        StateRecord {
            boot: self.boot.clone(),
            path: self.path.clone(),
            device: self.device.clone(),
            mib: self.mib,
            id,
            pending,
            raw_inode,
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
            Self::Tmpfs => format!("{base}/tmpfs.toml"),
            Self::Apfs => format!("{base}/user/apfs.toml"),
        }
    }
}

impl App {
    pub fn state_path(&self, kind: DiskKind) -> String {
        kind.state_file(&self.base)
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
        self.read_current(kind, boot, check)
            .with_context(|| format!("Could not verify the status of {}", kind.name()))
    }

    fn read_current(&self, kind: DiskKind, boot: &str, check: MountCheck) -> Result<Option<State>> {
        let file = self.state_path(kind);
        if !exists(&file)? {
            return Ok(None);
        }
        let bytes = if kind == DiskKind::Tmpfs {
            protected_file(&file)?;
            read(&file, 16384)?
        } else {
            read_user(&file, 16384, self.uid)?
        };
        let record: StateRecord = toml::from_str(std::str::from_utf8(&bytes)?)
            .context("Failed to parse the disk state file")?;
        if record.boot != boot {
            return Ok(None);
        }
        let state = record.decode(kind)?;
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
            let data = toml::to_string(&state.record())?;
            if kind == DiskKind::Apfs && self.admin {
                // 用户可写的 APFS 记录仍由降权子进程写入。
                self.write(kind.run_as(), &path, data.as_bytes(), 0o644)
            } else {
                atomic_state(&path, data.as_bytes())
            }
        })
    }
}
