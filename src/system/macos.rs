use anyhow::{Context, Result, bail, ensure};
use rustix::event::kqueue::{Event, EventFilter, EventFlags, VnodeEvents, kevent, kqueue};
use std::{
    ffi::CStr,
    fs::{self, File, TryLockError},
    io, mem,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
    ptr,
    time::{Duration, Instant},
};

pub(super) fn lock(file: &File, shared: bool, timeout: Duration) -> Result<(), TryLockError> {
    let attempt = if shared {
        File::try_lock_shared
    } else {
        File::try_lock
    };
    match attempt(file) {
        Err(TryLockError::WouldBlock) => {}
        result => return result,
    }
    let start = Instant::now();
    let change = Event::new(
        EventFilter::Vnode {
            vnode: file.as_raw_fd(),
            flags: VnodeEvents::from_bits_retain(libc::NOTE_FUNLOCK),
        },
        EventFlags::ADD | EventFlags::CLEAR,
        ptr::null_mut(),
    );
    // 队列的生命周期短于借用的文件。先订阅再尝试加锁，避免漏掉订阅前发生的解锁。
    let queue = kqueue()
        .ok()
        .filter(|q| unsafe { kevent(q, &[change], &mut [] as &mut [Event], None).is_ok() });
    loop {
        match attempt(file) {
            Err(TryLockError::WouldBlock) if start.elapsed() < timeout => {}
            result => return result,
        }
        // 不支持解锁通知时，保留原有的定时重试和总超时。
        let wait = timeout
            .saturating_sub(start.elapsed())
            .min(Duration::from_millis(100));
        if let Some(q) = &queue {
            // 文件仍在借用中，事件只负责唤醒。锁的归属始终以再次加锁的结果为准。
            match unsafe { kevent(q, &[], &mut [change], Some(wait)) } {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(TryLockError::Error(e.into())),
            }
        } else {
            std::thread::sleep(wait);
        }
    }
}

pub(super) fn sync_state(file: &File) -> io::Result<()> {
    // 本次开机的记录只需保证数据先于重命名落盘。旧设备不支持屏障时使用完整同步。
    loop {
        // fcntl 的此操作不读取第三个参数，文件描述符在调用期间保持打开。
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_BARRIERFSYNC) } != -1 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EINVAL | libc::ENOTSUP | libc::EOPNOTSUPP | libc::ENOTTY) => {
                return file.sync_all();
            }
            _ => return Err(error),
        }
    }
}

pub(super) fn home_directory(uid: u32) -> Result<String> {
    let mut buf = vec![0u8; 4096];
    loop {
        let mut entry = mem::MaybeUninit::uninit();
        let mut result = ptr::null_mut();
        // getpwuid_r 把字符串写入调用方的缓冲区，复制家目录后再释放。
        let code = unsafe {
            libc::getpwuid_r(
                uid,
                entry.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            )
        };
        if code == libc::ERANGE && buf.len() < 1024 * 1024 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code))
                .context("Could not read account information");
        }
        ensure!(!result.is_null(), "No account for UID {uid}");
        // 成功且 result 非空时，记录已初始化。字符串只在 buf 有效期内借用。
        let account = unsafe { entry.assume_init() };
        ensure!(
            account.pw_uid == uid && !account.pw_name.is_null() && !account.pw_dir.is_null(),
            "Invalid account for UID {uid}"
        );
        let name = unsafe { CStr::from_ptr(account.pw_name) }.to_str()?;
        let home = unsafe { CStr::from_ptr(account.pw_dir) }.to_str()?;
        ensure!(
            !name.contains('/') && !name.starts_with('-') && !name.is_empty(),
            "Invalid account name"
        );
        ensure!(
            home.starts_with("/Users/")
                && fs::canonicalize(home)? == Path::new(home)
                && fs::metadata(home)?.uid() == uid,
            "Invalid target user or home directory"
        );
        return Ok(home.into());
    }
}

fn sysctl<'a>(name: &CStr, buf: &'a mut [u8]) -> Result<&'a [u8]> {
    let mut len = buf.len();
    // 只读查询，内核通过 len 返回实际写入的字节数。
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error()).with_context(|| format!("Could not read {name:?}"));
    }
    buf.get(..len).context("Invalid sysctl response length")
}

pub(super) fn physical_memory() -> Result<u64> {
    Ok(u64::from_ne_bytes(
        sysctl(c"hw.memsize", &mut [0; 8])?.try_into()?,
    ))
}

pub(super) fn boot_session() -> Result<String> {
    let mut buf = [0; 64];
    let value = CStr::from_bytes_with_nul(sysctl(c"kern.bootsessionuuid", &mut buf)?)?.to_str()?;
    ensure!(!value.is_empty(), "Empty boot session ID");
    Ok(value.into())
}

#[derive(Debug, PartialEq)]
pub(crate) enum Mount {
    Tmpfs,
    Other,
}

fn matches_field(field: &[libc::c_char], value: &[u8]) -> bool {
    field.get(value.len()) == Some(&0) && field.iter().zip(value).all(|(&a, &b)| a as u8 == b)
}

pub(super) fn mount_at(path: &str) -> Result<Option<Mount>> {
    // 每次重新取快照。使用调用方缓冲区，避免 getmntinfo 的共享静态内存。
    let mut capacity = 32;
    loop {
        // statfs 仅由整数和定长数组构成，全零是有效初值。
        let mut mounts = vec![unsafe { mem::zeroed::<libc::statfs>() }; capacity];
        let bytes = mem::size_of_val(mounts.as_slice()).try_into()?;
        // 传入的字节数与可写缓冲区完全一致，MNT_NOWAIT 不要求远端卷刷新统计值。
        let count = unsafe { libc::getfsstat(mounts.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
        if count < 0 {
            return Err(io::Error::last_os_error()).context("Could not read the mount table");
        }
        ensure!(count > 0, "Empty mount table");
        if count as usize >= capacity {
            // 表填满时可能被截断，不能把未查到的路径视为空闲。
            if capacity >= 65536 {
                bail!("Mount table too large");
            }
            capacity *= 2;
            continue;
        }
        return Ok(mounts[..count as usize]
            .iter()
            .find(|m| matches_field(&m.f_mntonname, path.as_bytes()))
            .map(|m| {
                if matches_field(&m.f_fstypename, b"tmpfs")
                    && matches_field(&m.f_mntfromname, b"tmpfs")
                {
                    Mount::Tmpfs
                } else {
                    Mount::Other
                }
            }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_does_not_leave_a_waiter() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let held = File::open(dir.path())?;
        let other = File::open(dir.path())?;
        held.try_lock()?;
        for shared in [true, false] {
            assert!(matches!(
                lock(&other, shared, Duration::from_millis(2)),
                Err(TryLockError::WouldBlock)
            ));
        }
        drop(held);
        other.try_lock()?;
        Ok(())
    }

    #[test]
    fn read_only_system_queries() -> Result<()> {
        assert!(physical_memory()? > 0);
        assert!(!boot_session()?.is_empty());
        assert_eq!(mount_at("/")?, Some(Mount::Other));
        assert_eq!(mount_at("/not/a/mount/")?, None);
        Ok(())
    }

    #[test]
    fn match_entire_mount_field() {
        let field = "中\0后缀"
            .as_bytes()
            .iter()
            .map(|&b| b as libc::c_char)
            .collect::<Vec<_>>();
        assert!(matches_field(&field, "中".as_bytes()));
        assert!(!matches_field(&field, "中文".as_bytes()));
        assert!(!matches_field(
            &b"tmpfs2\0".map(|b| b as libc::c_char),
            b"tmpfs"
        ));
    }
}
