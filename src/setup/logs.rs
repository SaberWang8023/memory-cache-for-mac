use crate::{
    disk::DiskKind,
    system::{App, uid},
};
use anyhow::{Result, ensure};
use std::{
    fs::OpenOptions,
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

const LOG_LIMIT: u64 = 1024 * 1024;

impl App {
    pub fn rotate_log(&self, kind: DiskKind) -> Result<()> {
        let owner = match kind {
            DiskKind::Tmpfs if !cfg!(test) => 0,
            DiskKind::Tmpfs => uid(),
            DiskKind::Apfs => self.uid,
        };
        ensure!(
            uid() == owner,
            "Log rotation must run as the service account"
        );
        let service = self.service(kind);
        self.check_service_directories(&service)?;
        let path = service.log();
        let mut file = match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let info = file.metadata()?;
        ensure!(
            info.is_file() && info.uid() == owner && info.nlink() == 1 && info.mode() & 0o022 == 0,
            "Unsafe service log: {path}"
        );
        if info.len() <= LOG_LIMIT {
            return Ok(());
        }
        let archive = service.archive();
        self.check_managed_file(kind, &archive)?;
        let mut history = tempfile::NamedTempFile::new_in(&service.logs)?;
        io::copy(&mut file, &mut history)?;
        history.as_file().sync_all()?;
        history.persist(archive)?;
        // launchd 已打开输出描述符，保留活动日志的 inode。
        file.set_len(0)?;
        Ok(())
    }
}
