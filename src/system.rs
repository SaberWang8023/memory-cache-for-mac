mod directories;
mod macos;

pub(crate) use directories::prepare;
pub(crate) use macos::Mount;

use crate::{config::Level, i18n::tr};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    fs::{self, File, OpenOptions, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunAs {
    Current,
    InstallationOwner,
}

enum MissingDir {
    Create,
    Allow,
}

pub const BASE: &str = "/Library/Application Support/Ramdisk";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

pub fn uid() -> u32 {
    // geteuid 不读取指针，也不会失败。
    unsafe { libc::geteuid() }
}

pub fn protected_file(path: &str) -> Result<()> {
    protected(path, |metadata| metadata.is_file() && metadata.nlink() == 1)
}

pub(crate) fn protected_dir(path: &str) -> Result<()> {
    protected(path, fs::Metadata::is_dir)
}

fn protected(path: &str, valid_type: impl FnOnce(&fs::Metadata) -> bool) -> Result<()> {
    let m = fs::symlink_metadata(path).with_context(|| {
        format!(
            "{} {path}",
            tr(
                "无法读取，请检查 ramdisk init 是否成功完成。",
                "Check that 'ramdisk init' completed successfully. Cannot read"
            )
        )
    })?;
    let owner = if cfg!(test) { uid() } else { 0 };
    ensure!(
        valid_type(&m) && m.uid() == owner && m.mode() & 0o022 == 0,
        "{path} {}",
        tr(
            "必须归 root 所有，不能是链接，且不允许组或其他用户写入。",
            "must be owned by root, must not be a link, and must not be writable by the group or other users"
        )
    );
    Ok(())
}

pub fn exists(path: &str) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub fn read(path: impl AsRef<Path>, max: u64) -> Result<Vec<u8>> {
    read_checked(path.as_ref(), max, None)
}

pub fn read_user(path: &str, max: u64, owner: u32) -> Result<Vec<u8>> {
    read_checked(Path::new(path), max, Some(owner))
}

fn read_checked(path: &Path, max: u64, owner: Option<u32>) -> Result<Vec<u8>> {
    let flags = if owner.is_some() {
        libc::O_NOFOLLOW_ANY
    } else {
        libc::O_NOFOLLOW
    };
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(flags | libc::O_NONBLOCK)
        .open(path)?;
    let meta = f.metadata()?;
    ensure!(
        meta.is_file() && owner.is_none_or(|id| meta.uid() == id && meta.nlink() == 1),
        "Unsafe file type, link count, or ownership for {}",
        path.display()
    );
    let mut bytes = Vec::with_capacity(meta.len().min(max) as usize + 1);
    f.take(max + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= max,
        "File exceeds {max} bytes: {}",
        path.display()
    );
    Ok(bytes)
}

pub fn atomic(path: &str, data: &[u8], mode: u32) -> Result<()> {
    let temp = staged_file(path, data, mode)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

pub fn atomic_state(path: &str, data: &[u8]) -> Result<()> {
    let temp = staged_file(path, data, 0o644)?;
    macos::sync_state(temp.as_file())?;
    temp.persist(path)?;
    Ok(())
}

fn staged_file(path: &str, data: &[u8], mode: u32) -> Result<tempfile::NamedTempFile> {
    match fs::symlink_metadata(path) {
        Ok(m) => ensure!(
            m.is_file(),
            "Refusing to replace {path} because it is not a regular file"
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut temp = tempfile::NamedTempFile::new_in(
        Path::new(path)
            .parent()
            .context("Invalid destination path")?,
    )?;
    temp.write_all(data)?;
    if uid() == 0 {
        std::os::unix::fs::fchown(temp.as_file(), None, Some(0))?;
    }
    temp.as_file()
        .set_permissions(Permissions::from_mode(mode))?;
    Ok(temp)
}

pub fn elevate(
    program: &str,
    args: &[&str],
    input: Option<&[u8]>,
    non_interactive: bool,
) -> Result<()> {
    let mut cmd = Command::new("/usr/bin/sudo");
    if non_interactive {
        cmd.arg("-n");
    }
    cmd.env("LC_ALL", tr("zh_CN.UTF-8", "en_US.UTF-8"));
    cmd.arg("--").arg(program).args(args);
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.spawn()?;
    if let Some(data) = input {
        child.stdin.take().unwrap().write_all(data)?;
    }
    let status = child.wait()?;
    use std::os::unix::process::ExitStatusExt;
    if status.code() == Some(2) {
        return Err(crate::args::UsageError::new(tr(
            "管理员命令参数无效",
            "Invalid arguments to privileged command",
        ))
        .into());
    }
    if status.code() == Some(130) || status.signal() == Some(libc::SIGINT) {
        return Err(crate::ui::Interrupted.into());
    }
    ensure!(
        status.success(),
        tr(
            "管理员操作未完成，请检查授权",
            "Administrative operation failed. Check authorization."
        )
    );
    Ok(())
}

#[derive(Debug)]
pub struct CommandExit(pub i32);

impl std::fmt::Display for CommandExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "exit code {}", self.0)
    }
}

impl std::error::Error for CommandExit {}

fn output(cmd: Command, input: Option<&[u8]>) -> Result<Vec<u8>> {
    collect_output(spawn_output(cmd, input)?)
}

fn spawn_output(mut cmd: Command, input: Option<&[u8]>) -> Result<(Command, Child)> {
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .with_context(|| format!("Could not launch {cmd:?}"))?;
    if let Some(bytes) = input {
        child.stdin.take().unwrap().write_all(bytes)?;
    }
    Ok((cmd, child))
}

fn collect_output((cmd, child): (Command, Child)) -> Result<Vec<u8>> {
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let message = format!(
            "{cmd:?} failed: {} {}",
            String::from_utf8_lossy(&out.stderr).trim(),
            String::from_utf8_lossy(&out.stdout).trim()
        );
        if let Some(code) = out.status.code() {
            return Err(CommandExit(code)).context(message);
        }
        bail!("{message} ({})", out.status);
    }
    Ok(out.stdout)
}

fn parallel_queries(commands: [Command; 2]) -> [Result<Vec<u8>>; 2] {
    // 两条只读命令先全部启动，再按原顺序收集结果。任一项失败也要回收另一项。
    commands
        .map(|cmd| spawn_output(cmd, None))
        .map(|job| job.and_then(collect_output))
}

#[cfg(test)]
pub type Mock = Box<dyn Fn(RunAs, &str, &[&str]) -> Result<Vec<u8>>>;

pub struct App {
    pub admin: bool,
    pub uid: u32,
    pub home: String,
    pub base: String,
    pub library: String,
    pub volumes: String,
    pub device_dir: String,
    pub tmpfs: bool,
    pub level: Level,
    #[cfg(test)]
    pub mock: Mock,
}

impl App {
    pub fn for_setup() -> Result<Self> {
        Self::new(true)
    }

    pub fn installed() -> Result<Self> {
        Self::new(false)
    }

    fn new(setup: bool) -> Result<Self> {
        let admin = uid() == 0;
        let actor = if admin {
            env::var("SUDO_UID")
                .ok()
                .map(|s| s.parse::<u32>())
                .transpose()?
                .unwrap_or(0)
        } else {
            uid()
        };
        let owner = format!("{BASE}/owner.uid");
        let target = if setup && !exists(&owner)? {
            ensure!(
                actor != 0,
                tr(
                    "请用管理内存盘的普通账户执行 ramdisk init。",
                    "Run 'ramdisk init' as the user who will manage the RAM disk"
                )
            );
            actor
        } else {
            ensure!(
                exists(BASE)?,
                tr(
                    "尚未初始化，请运行 ramdisk init",
                    "Not installed. Run ramdisk init."
                )
            );
            protected_dir(BASE)?;
            protected_file(&owner)?;
            let id = fs::read_to_string(&owner)?.trim().parse::<u32>()?;
            ensure!(
                id != 0 && (actor == 0 || actor == id),
                tr(
                    "仅安装账户可管理内存盘",
                    "Only the user who installed ramdisk can manage the RAM disk"
                )
            );
            id
        };
        Ok(Self {
            admin,
            uid: target,
            home: macos::home_directory(target)?,
            base: BASE.into(),
            library: "/Library".into(),
            volumes: "/Volumes".into(),
            device_dir: "/dev".into(),
            tmpfs: fs::metadata("/sbin/mount_tmpfs")
                .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0),
            level: Level::Warn,
            #[cfg(test)]
            mock: Box::new(|_, _, _| bail!("测试中禁止执行系统命令")),
        })
    }

    pub fn binary(&self) -> String {
        format!("{}/ramdisk", self.base)
    }

    pub fn lock(&self) -> Result<File> {
        self.acquire_lock(false)
    }

    pub fn status_lock(&self) -> Result<File> {
        self.acquire_lock(true)
    }

    fn acquire_lock(&self, shared: bool) -> Result<File> {
        protected_dir(&self.base)?;
        let file = File::open(&self.base)?;
        if let Err(e) = macos::lock(&file, shared, Duration::from_secs(30)) {
            bail!("Could not acquire the ramdisk lock ({e}). Try again later.");
        }
        Ok(file)
    }

    pub fn bytes(&self, run_as: RunAs, program: &str, args: &[&str]) -> Result<Vec<u8>> {
        #[cfg(test)]
        {
            (self.mock)(run_as, program, args)
        }
        #[cfg(not(test))]
        {
            output(self.command(run_as, program, args), None)
        }
    }

    pub fn query_pair(&self, program: &str, queries: [&[&str]; 2]) -> [Result<Vec<u8>>; 2] {
        if cfg!(test) {
            return queries.map(|args| self.bytes(RunAs::Current, program, args));
        }
        parallel_queries(queries.map(|args| self.command(RunAs::Current, program, args)))
    }

    fn command(&self, run_as: RunAs, program: &str, args: &[&str]) -> Command {
        let mut cmd = if run_as == RunAs::InstallationOwner && self.admin {
            let mut cmd = Command::new("/usr/bin/sudo");
            cmd.args(["-n", "-H", "-u", &format!("#{}", self.uid), "--", program]);
            cmd
        } else {
            Command::new(program)
        };
        cmd.env_clear()
            .env("PATH", SYSTEM_PATH)
            .env("LC_ALL", "en_US.UTF-8");
        if !self.home.is_empty() && !self.admin {
            cmd.env("HOME", &self.home);
        }
        cmd.args(args);
        cmd
    }

    pub fn run(&self, run_as: RunAs, program: &str, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8(self.bytes(run_as, program, args)?)?
            .trim_end_matches('\n')
            .to_owned())
    }

    pub fn physical_memory(&self) -> Result<u64> {
        #[cfg(test)]
        return Ok(self.run(RunAs::Current, "hw.memsize", &[])?.parse()?);
        #[cfg(not(test))]
        macos::physical_memory()
    }

    pub fn boot_session(&self) -> Result<String> {
        #[cfg(test)]
        return self.run(RunAs::Current, "kern.bootsessionuuid", &[]);
        #[cfg(not(test))]
        macos::boot_session()
    }

    pub fn mount_at(&self, path: &str) -> Result<Option<Mount>> {
        #[cfg(test)]
        return Ok(
            match self.run(RunAs::Current, "mount_at", &[path])?.as_str() {
                "tmpfs" => Some(Mount::Tmpfs),
                "" => None,
                _ => Some(Mount::Other),
            },
        );
        #[cfg(not(test))]
        macos::mount_at(path)
    }

    pub fn write(&self, run_as: RunAs, path: &str, data: &[u8], mode: u32) -> Result<()> {
        if run_as == RunAs::InstallationOwner && self.admin && !cfg!(test) {
            // 仅在降权后的子进程中打开用户可写目录。
            let exe = self.binary();
            protected_file(&exe)?;
            let cmd = self.command(RunAs::InstallationOwner, &exe, &["_write", path]);
            output(cmd, Some(data))?;
        } else {
            atomic(path, data, mode)?;
        }
        Ok(())
    }

    pub fn remove(&self, run_as: RunAs, path: &str) -> Result<()> {
        if !exists(path)? {
            return Ok(());
        }
        if run_as == RunAs::InstallationOwner && self.admin && !cfg!(test) {
            self.run(RunAs::InstallationOwner, "/bin/rm", &["-f", path])?;
        } else {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    pub fn create_dirs(&self, base: &str, sub: &str) -> Result<()> {
        self.walk_dirs(base, sub, MissingDir::Create)
    }

    pub fn check_dirs(&self, base: &str, sub: &str) -> Result<()> {
        self.walk_dirs(base, sub, MissingDir::Allow)
    }

    fn walk_dirs(&self, base: &str, sub: &str, missing: MissingDir) -> Result<()> {
        ensure!(
            fs::symlink_metadata(base)?.is_dir(),
            "Invalid base directory: {base}"
        );
        let mut path = base.to_owned();
        for part in sub.split('/') {
            path.push('/');
            path.push_str(part);
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if matches!(missing, MissingDir::Allow) {
                        return Ok(());
                    }
                    self.run(
                        RunAs::InstallationOwner,
                        "/bin/mkdir",
                        &["-m", "700", &path],
                    )?;
                    fs::symlink_metadata(&path)?
                }
                Err(e) => return Err(e.into()),
            };
            ensure!(
                meta.is_dir(),
                "Expected a directory at {path}. Symbolic links are not allowed"
            );
        }
        Ok(())
    }

    pub fn log_elapsed(&self, stage: &str, elapsed: Duration) {
        self.log(
            Level::Debug,
            format_args!(
                "pid={} {stage}: {:.3} ms",
                std::process::id(),
                elapsed.as_secs_f64() * 1000.0
            ),
        );
    }

    pub fn timed<T>(&self, stage: &str, operation: impl FnOnce() -> T) -> T {
        if self.level != Level::Debug {
            return operation();
        }
        let start = Instant::now();
        let result = operation();
        self.log_elapsed(stage, start.elapsed());
        result
    }

    pub fn log(&self, level: Level, msg: impl std::fmt::Display) {
        if level > self.level {
            return;
        }
        if level <= Level::Warn {
            write_log(io::stderr().lock(), level, msg);
        } else {
            write_log(io::stdout().lock(), level, msg);
        }
    }
}

pub(crate) fn write_log(mut out: impl Write, level: Level, msg: impl std::fmt::Display) {
    let label = level.name();
    // 日志管道可能提前关闭，不能因此打断挂载后的身份核验和状态写入。
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let _ = writeln!(
        out,
        "[{}.{:03}] [{label}] {msg}",
        now.as_secs(),
        now.subsec_millis()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_pair_keeps_results_in_order_after_failure() -> Result<()> {
        let root = tempfile::tempdir()?;
        let missing = root.path().join("不存在的命令");
        let data = vec![42; 256 * 1024];
        let file = root.path().join("输出");
        fs::write(&file, &data)?;
        let cat = || {
            let mut cmd = Command::new("/bin/cat");
            cmd.arg(&file);
            cmd
        };
        let [failed, other] = parallel_queries([Command::new(missing), cat()]);
        assert!(failed.is_err());
        assert_eq!(other?, data);
        let [first, failed] = parallel_queries([cat(), Command::new("/usr/bin/false")]);
        assert_eq!(first?, data);
        assert!(matches!(
            failed.unwrap_err().downcast_ref::<CommandExit>(),
            Some(CommandExit(1))
        ));
        Ok(())
    }

    #[test]
    fn logging_tolerates_closed_pipe() -> Result<()> {
        let (reader, mut writer) = io::pipe()?;
        drop(reader);
        for level in [Level::Debug, Level::Info, Level::Warn] {
            write_log(&mut writer, level, "管道已关闭");
        }
        Ok(())
    }
}
