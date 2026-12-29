use anyhow::Result;
use std::{
    fs::{self, Permissions},
    io::Write,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    process::{Command, Stdio},
};

#[test]
fn prepare_preserves_searchable_parents_and_creates_private_directories() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let base = dir.path().canonicalize()?;
    let parent = base.join("已有目录");
    fs::create_dir(&parent)?;
    fs::set_permissions(&parent, Permissions::from_mode(0o300))?;
    fs::set_permissions(&base, Permissions::from_mode(0o300))?;

    for mask in [0o277, 0o477, 0o777] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ramdisk"));
        command
            .arg("_prepare")
            .arg(&base)
            .arg("marker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // 仅在子进程中执行不分配内存的 umask 系统调用，避免影响并行测试。
        unsafe {
            command.pre_exec(move || {
                libc::umask(mask);
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        write!(
            child.stdin.take().unwrap(),
            "已有目录/{mask:o}/子目录\0同级目录"
        )?;
        let output = child.wait_with_output()?;
        assert!(output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let created = parent.join(format!("{mask:o}"));
        for path in [&created, &created.join("子目录")] {
            assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o700);
        }
    }
    assert!(base.join("同级目录").is_dir());
    assert!(base.join(".metadata_never_index").is_file());
    for path in [&base, &parent] {
        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o300);
        fs::set_permissions(path, Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[test]
fn prepare_rejects_links_in_a_shared_prefix() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let base = dir.path().canonicalize()?;
    fs::create_dir_all(base.join("目录/已有/父目录"))?;
    fs::create_dir_all(base.join("外部/父目录"))?;
    std::os::unix::fs::symlink(base.join("外部"), base.join("目录/链接"))?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_ramdisk"))
        .arg("_prepare")
        .arg(&base)
        .arg("dirs")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    write!(
        child.stdin.take().unwrap(),
        "目录/已有/父目录/一\0目录/已有/父目录/二\0目录/链接/父目录/三"
    )?;
    assert!(!child.wait_with_output()?.status.success());
    assert!(base.join("目录/已有/父目录/一").is_dir());
    assert!(base.join("目录/已有/父目录/二").is_dir());
    assert!(!base.join("外部/父目录/三").exists());
    Ok(())
}
