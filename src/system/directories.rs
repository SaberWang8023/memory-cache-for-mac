use super::{App, RunAs, output, protected_file};
use crate::config::{Level, relative};
use anyhow::{Context, Result, ensure};
use rustix::{
    fs::{AtFlags, CWD, FileType, Mode, OFlags, mkdirat, openat, statat},
    io::Errno,
    process::{chdir, fchdir},
};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

enum Directory {
    Open(OwnedFd),
    Current,
}

impl AsFd for Directory {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Open(fd) => fd.as_fd(),
            Self::Current => CWD,
        }
    }
}

impl Directory {
    fn identity(&self) -> Result<(libc::dev_t, libc::ino_t)> {
        let info = statat(self, ".", AtFlags::empty())?;
        Ok((info.st_dev, info.st_ino))
    }
}

fn open_fd(parent: &Directory, path: &str) -> rustix::io::Result<OwnedFd> {
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW_ANY | OFlags::CLOEXEC;
    // 只需搜索目录。旧版 macOS 若不识别 O_SEARCH，仍保留目录和符号链接检查。
    let search = OFlags::from_bits_retain(libc::O_SEARCH as u32);
    match openat(parent, path, flags | search, Mode::empty()) {
        Err(Errno::INVAL) => openat(parent, path, flags | OFlags::RDONLY, Mode::empty()),
        result => result,
    }
}

fn open_directory(parent: &Directory, path: &str) -> Result<Directory> {
    match open_fd(parent, path) {
        Ok(fd) => return Ok(Directory::Open(fd)),
        Err(Errno::ACCESS) => {}
        Err(e) => return Err(e.into()),
    }

    // 旧系统可能只能通过 chdir 进入不可读的目录。仅在独立的 _prepare 进程中使用，
    // 逐段拒绝链接，并在进入后确认目录身份，确认前不写入任何内容。
    if path.starts_with('/') {
        chdir("/")?;
    } else if let Directory::Open(fd) = parent {
        fchdir(fd)?;
    }
    for part in path.split('/').filter(|part| !part.is_empty()) {
        let expected = statat(CWD, part, AtFlags::SYMLINK_NOFOLLOW)?;
        ensure!(
            FileType::from_raw_mode(expected.st_mode) == FileType::Directory,
            "Expected a directory at {part}"
        );
        chdir(part)?;
        ensure!(
            (expected.st_dev, expected.st_ino) == Directory::Current.identity()?,
            "Directory changed while entering {part}"
        );
    }
    Ok(Directory::Current)
}

fn create_relative(base: &Directory, path: &str) -> Result<()> {
    relative(path)?;
    // 始终相对已打开的父目录操作，拒绝现有或并发替换的符号链接。
    // 相邻路径常共享多级父目录。每次从根重新打开整个前缀，拒绝任意一段的链接。
    // 前缀尚未创建或需要 chdir 兼容处理时，仍逐级处理。
    let (mut parent, rest) = match path.rsplit_once('/') {
        Some((prefix, leaf)) if let Ok(fd) = open_fd(base, prefix) => {
            (Some(Directory::Open(fd)), leaf)
        }
        _ => (None, path),
    };
    for part in rest.split('/') {
        let dir = parent.as_ref().unwrap_or(base);
        match mkdirat(dir, part, Mode::RWXU) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
        parent = Some(open_directory(dir, part)?);
    }
    Ok(())
}

// 返回 false 仅表示可选的索引标记创建失败，目录错误需要保留待初始化状态。
pub(crate) fn prepare(base: &str, paths: &str, marker: bool) -> Result<bool> {
    ensure!(base.starts_with('/'), "Expected an absolute base directory");
    let mut root = open_directory(&Directory::Current, base)?;
    let original = match root {
        Directory::Open(_) => None,
        Directory::Current => Some(root.identity()?),
    };
    for path in paths.split_terminator('\0') {
        ensure!(
            base.len() + 1 + path.len() < 1024,
            "Directory path is too long"
        );
        create_relative(&root, path).with_context(|| format!("Could not create {base}/{path}"))?;
        if let Some(identity) = original {
            root = open_directory(&Directory::Current, base)?;
            ensure!(root.identity()? == identity, "Base directory changed");
        }
    }
    if !marker {
        return Ok(true);
    }
    let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(matches!(
        openat(
            &root,
            ".metadata_never_index",
            flags,
            Mode::from_raw_mode(0o644)
        ),
        Ok(_) | Err(Errno::EXIST)
    ))
}

impl App {
    pub fn prepare_directories(
        &self,
        base: &str,
        directories: &[String],
        marker: bool,
    ) -> Result<()> {
        if directories.is_empty() && !marker {
            return Ok(());
        }
        // 配置禁止控制字符。使用标准输入传递列表，不受命令行长度限制。
        let paths = directories.join("\0");
        // 普通用户也在独立进程中建目录，避免修改管理进程的 umask。
        let flag = if marker { "marker" } else { "dirs" };
        let response = if cfg!(test) {
            self.bytes(RunAs::InstallationOwner, "_prepare", &[base, flag, &paths])?
        } else {
            let exe = self.binary();
            protected_file(&exe)?;
            let cmd = self.command(RunAs::InstallationOwner, &exe, &["_prepare", base, flag]);
            output(cmd, Some(paths.as_bytes()))?
        };
        if !response.is_empty() {
            self.log(
                Level::Warn,
                "Could not create the .metadata_never_index file",
            );
        }
        Ok(())
    }
}
