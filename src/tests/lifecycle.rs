use super::fixture::{Fixture, MountFailure};
use crate::{
    disk::DiskKind::{Apfs, Tmpfs},
    manager::ManageOutcome,
    system::exists,
};
use anyhow::Result;
use std::{fs, os::unix::fs::symlink};

#[test]
fn start_is_idempotent_and_stop_survives_bad_config() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set("[tmpfs]\nauto_start=false\ndirectories=['中文 名称/子目录','$(echo BAD)']");
    fixture.run("_auto tmpfs")?;
    assert!(fixture.mac.borrow().tmp.is_empty());
    fixture.app.admin = false;
    assert_eq!(fixture.run("start")?, ManageOutcome::NeedsAdmin);
    fixture.app.admin = true;
    fixture.run("start")?;
    fixture.run("start")?;
    assert_eq!(fixture.mac.borrow().creates, 1);
    for dir in ["中文 名称/子目录", "$(echo BAD)", ".metadata_never_index"] {
        assert!(exists(&format!("{}/{dir}", fixture.mac.borrow().tmp))?);
    }
    assert!(fixture.app.uninstall(true).is_err());
    fixture.set("bad");
    assert!(fixture.run("restart --yes").is_err());
    fixture.mac.borrow_mut().tmp_busy = true;
    assert!(fixture.run("stop --yes").is_err());
    assert!(exists(&fixture.app.state_path(Tmpfs))?);
    fixture.mac.borrow_mut().tmp_busy = false;
    fixture.run("stop --yes")?;
    assert!(fixture.mac.borrow().tmp.is_empty());
    Ok(())
}

#[test]
fn foreign_mount_and_changed_identity_are_never_removed() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.run("start")?;
    fixture.mac.borrow_mut().boot += 1;
    fixture.run("stop --yes")?;
    assert!(fixture.run("start").is_err());
    fixture.mac.borrow_mut().boot -= 1;
    let state = fixture.app.state_path(Tmpfs);
    let content = fs::read_to_string(&state)?;
    fs::write(&state, content.replace("id = \"", "id = \"bad"))?;
    assert!(fixture.run("stop --yes").is_err());
    assert!(!fixture.mac.borrow().tmp.is_empty());
    Ok(())
}

#[test]
fn restart_protects_existing_data() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.run("start")?;
    let busy = format!("{}/busy", fixture.app.home);
    fs::create_dir(&busy)?;
    fs::write(format!("{busy}/keep"), "保留")?;
    fixture.set("tmpfs.mount_point='~/busy'");
    assert!(fixture.run("restart --yes").is_err());
    symlink(&busy, format!("{}/link", fixture.app.home))?;
    fixture.set("tmpfs.mount_point='~/link/sub'");
    assert!(fixture.run("restart --yes").is_err());
    assert_eq!(fixture.mac.borrow().creates, 1);
    assert!(!fixture.mac.borrow().tmp.is_empty());
    Ok(())
}

#[test]
fn retry_partial_initialization() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.mac.borrow_mut().no_downloads = true;
    fixture.set("apfs.enabled=true");
    assert!(fixture.run("start").is_err());
    let file = format!("{}/keep", fixture.mac.borrow().tmp);
    fs::write(&file, "保留")?;
    fixture.mac.borrow_mut().no_downloads = false;
    fixture.run("start")?;
    assert_eq!(fs::read_to_string(file)?, "保留");
    assert_eq!(
        (fixture.mac.borrow().creates, fixture.mac.borrow().images),
        (1, 1)
    );
    for kind in [Tmpfs, Apfs] {
        assert!(
            !fixture
                .app
                .current(kind, "0")?
                .unwrap()
                .needs_initialization()
        );
    }
    Ok(())
}

#[test]
fn apfs_stop_queries_diskutil_once_per_check_on_fallback() -> Result<()> {
    for admin in [false, true] {
        let mut fixture = Fixture::ready();
        fixture.app.admin = admin;
        fixture.set("tmpfs.enabled=false\napfs.enabled=true");
        fixture.run("start apfs")?;

        // 模拟计划生成后卷被替换，停盘前必须重新核对身份。
        let planned = fixture.app.current(Apfs, "0")?.unwrap();
        fixture.mac.borrow_mut().changed = true;
        assert!(fixture.app.stop(Apfs, &planned).is_err());
        assert!(fixture.mac.borrow().attached);

        fixture.mac.borrow_mut().changed = false;
        fixture.mac.borrow_mut().diskutil_info_calls = 0;
        fixture.run("stop apfs --yes")?;
        // 原生查询不可用时，生成计划和实际停盘各查询一次。
        assert_eq!(fixture.mac.borrow().diskutil_info_calls, 2);
        assert!(!fixture.mac.borrow().attached);
    }
    Ok(())
}

#[test]
fn apfs_safety_and_no_elevation() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.app.admin = false;
    fixture.set("tmpfs.enabled=false\napfs.enabled=true");
    assert_eq!(fixture.run("_auto apfs")?, ManageOutcome::Done);
    fixture.mac.borrow_mut().foreign = true;
    assert!(fixture.run("stop apfs --yes").is_err());
    fixture.mac.borrow_mut().foreign = false;
    fixture.mac.borrow_mut().changed = true;
    assert!(fixture.run("stop --yes").is_err());
    fixture.mac.borrow_mut().changed = false;
    fixture.mac.borrow_mut().wrong_store = true;
    assert!(fixture.run("stop --yes").is_err());
    fixture.mac.borrow_mut().wrong_store = false;
    fixture.set("tmpfs.enabled=false\napfs.enabled=true\napfs.volume_name='我的 缓存'");
    assert_eq!(fixture.run("restart apfs --yes")?, ManageOutcome::Done);
    assert!(fixture.mac.borrow().apfs.ends_with("我的 缓存"));
    fixture.set("tmpfs.enabled=false");
    fixture.run("restart --yes")?;
    assert!(!fixture.mac.borrow().attached);
    Ok(())
}

#[test]
fn partial_failure_and_actual_capacity() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.mac.borrow_mut().bad_format = true;
    fixture.set("apfs.enabled=true\napfs.size='6G'");
    assert!(fixture.run("start").is_err());
    assert!(!fixture.mac.borrow().attached);
    assert!(!fixture.mac.borrow().tmp.is_empty());
    fixture.mac.borrow_mut().bad_format = false;
    fixture.run("start")?;
    fixture.set("tmpfs.size='4G'");
    assert!(fixture.run("restart tmpfs --yes").is_err());
    assert_eq!(fixture.mac.borrow().creates, 1);
    assert!(fixture.mac.borrow().attached);
    Ok(())
}

#[test]
fn malformed_or_linked_user_records_block_detach() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set("tmpfs.enabled=false\napfs.enabled=true");
    fixture.run("start")?;
    let path = fixture.app.state_path(Apfs);
    let copy = format!("{path}.extra");
    fs::hard_link(&path, &copy)?;
    assert!(fixture.run("stop --yes").is_err());
    fs::remove_file(&path)?;
    symlink(&copy, &path)?;
    assert!(fixture.run("stop --yes").is_err());
    fs::remove_file(&path)?;
    fs::write(&path, "不是运行记录")?;
    assert!(fixture.run("stop --yes").is_err());
    assert!(fixture.mac.borrow().attached);
    Ok(())
}

#[test]
fn pending_disk_rejects_size_change_without_data_loss() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.mac.borrow_mut().no_downloads = true;
    assert!(fixture.run("start").is_err());
    fixture.set("tmpfs.size='1G'");
    fixture.mac.borrow_mut().no_downloads = false;
    assert!(fixture.run("start").is_err());
    assert_eq!(fixture.mac.borrow().creates, 1);
    assert!(
        fixture
            .app
            .current(Tmpfs, "0")?
            .unwrap()
            .needs_initialization()
    );
    Ok(())
}

#[test]
fn apfs_checks_minimum_before_stopping_live_volume() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set("tmpfs.enabled=false\napfs.enabled=true\napfs.size='9M'");
    fixture.run("start apfs")?;
    let keep = format!("{}/keep", fixture.mac.borrow().apfs);
    fs::write(&keep, "保留")?;
    for size in ["1M", "8m"] {
        fixture.set(&format!(
            "tmpfs.enabled=false\napfs.enabled=true\napfs.size='{size}'"
        ));
        assert!(fixture.app.validate(&fixture.app.raw()?).is_err());
        assert!(fixture.run("restart apfs --yes").is_err());
        assert_eq!(fs::read_to_string(&keep)?, "保留");
    }
    assert_eq!(fixture.mac.borrow().images, 1);
    fixture.run("stop apfs --yes")?;
    Ok(())
}

#[test]
fn apfs_start_checks_only_selected_mount_path() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set("apfs.enabled=true");
    fixture.app.validate(&fixture.app.raw()?)?;
    symlink(&fixture.app.home, format!("{}/tmpfs", fixture.app.home))?;
    assert!(fixture.app.validate(&fixture.app.raw()?).is_err());
    assert!(fixture.run("start tmpfs").is_err());
    fixture.app.admin = false;
    for action in ["start apfs", "_auto apfs", "restart apfs --yes"] {
        assert_eq!(fixture.run(action)?, ManageOutcome::Done);
        assert!(fixture.mac.borrow().attached);
        fixture.run("stop apfs --yes")?;
    }
    assert_eq!(fixture.mac.borrow().creates, 0);
    Ok(())
}

#[test]
fn apfs_rechecks_image_before_rolling_back_attach() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set("apfs.enabled=true");
    fixture.mac.borrow_mut().info_failures = 1;
    assert!(fixture.run("start apfs").is_err());
    assert!(!fixture.mac.borrow().attached);
    assert!(!exists(&fixture.app.state_path(Apfs))?);
    fixture.run("start apfs")?;
    assert!(fixture.mac.borrow().attached);
    Ok(())
}

#[test]
fn interrupted_attach_remains_accounted_for_until_safe_cleanup() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set("apfs.enabled=true\napfs.size='6G'");
    fixture.mac.borrow_mut().info_failures = 2;
    assert!(fixture.run("start apfs").is_err());
    assert!(fixture.mac.borrow().attached);
    assert!(exists(&fixture.app.state_path(Apfs))?);
    fixture.run("status apfs")?;
    assert!(fixture.run("start apfs").is_err());
    assert!(fixture.run("restart apfs --yes").is_err());
    assert!(fixture.app.uninstall(true).is_err());
    assert_eq!(fixture.mac.borrow().images, 1);
    fixture.set("tmpfs.size='4G'");
    assert!(fixture.run("start tmpfs").is_err());
    assert_eq!(fixture.mac.borrow().creates, 0);
    fixture.mac.borrow_mut().foreign = true;
    assert!(fixture.run("stop apfs --yes").is_err());
    fixture.mac.borrow_mut().foreign = false;
    fixture.mac.borrow_mut().apfs = "已有分区".into();
    assert!(fixture.run("stop apfs --yes").is_err());
    fixture.mac.borrow_mut().apfs.clear();
    assert!(fixture.mac.borrow().attached);
    fixture.set("无效配置");
    fixture.run("stop apfs --yes")?;
    assert!(!fixture.mac.borrow().attached);
    assert!(!exists(&fixture.app.state_path(Apfs))?);
    Ok(())
}

#[test]
fn interrupted_attach_does_not_detach_reused_device_number() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set("apfs.enabled=true");
    fixture.mac.borrow_mut().info_failures = 2;
    assert!(fixture.run("start apfs").is_err());
    let node = fixture.dir.path().join("dev/disk42");
    fs::rename(&node, node.with_extension("old"))?;
    fs::File::create_new(&node)?;
    assert!(fixture.run("stop apfs --yes").is_err());
    assert!(fixture.mac.borrow().attached);
    Ok(())
}

#[test]
fn restart_preserves_disk_if_other_disk_cannot_release_capacity() -> Result<()> {
    for busy in [Tmpfs, Apfs] {
        let mut fixture = Fixture::ready();
        let large_tmp = "tmpfs.size='6G'\napfs.enabled=true\napfs.size='2G'";
        let large_apfs = "tmpfs.size='2G'\napfs.enabled=true\napfs.size='6G'";
        let (initial, changed) = if busy == Tmpfs {
            (large_tmp, large_apfs)
        } else {
            (large_apfs, large_tmp)
        };
        fixture.set(initial);
        fixture.run("start")?;
        let tmp = format!("{}/keep", fixture.mac.borrow().tmp);
        let apfs = format!("{}/keep", fixture.mac.borrow().apfs);
        fs::write(&tmp, "保留")?;
        fs::write(&apfs, "保留")?;
        fixture.mac.borrow_mut().tmp_busy = busy == Tmpfs;
        fixture.mac.borrow_mut().apfs_busy = busy == Apfs;
        fixture.set(changed);
        assert!(fixture.run("restart --yes").is_err());
        assert_eq!(fs::read_to_string(&tmp)?, "保留");
        assert_eq!(fs::read_to_string(&apfs)?, "保留");
        fixture.mac.borrow_mut().tmp_busy = false;
        fixture.mac.borrow_mut().apfs_busy = false;
        fixture.run("restart --yes")?;
        assert!(!exists(&tmp)? && !exists(&apfs)?);
    }
    Ok(())
}

#[test]
fn failed_tmpfs_mount_releases_unused_path() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.mac.borrow_mut().mount_failure = Some(MountFailure::BeforeMount);
    assert!(fixture.run("start tmpfs").is_err());
    assert!(!exists(&fixture.app.state_path(Tmpfs))?);

    let path = format!("{}/tmpfs", fixture.app.home);
    fs::remove_dir(&path)?;
    symlink(&fixture.app.home, &path)?;
    fixture.set("tmpfs.enabled=false\napfs.enabled=true");
    fixture.run("start apfs")?;
    fixture.run("stop apfs --yes")?;
    fixture.app.uninstall(true)?;
    Ok(())
}

#[test]
fn failed_tmpfs_command_keeps_unconfirmed_mount() -> Result<()> {
    for query_fails in [false, true] {
        let mut fixture = Fixture::ready();
        fixture.mac.borrow_mut().mount_failure = Some(MountFailure::AfterMount);
        fixture.mac.borrow_mut().fail_mount_query = query_fails;
        assert!(fixture.run("start tmpfs").is_err());
        assert!(exists(&fixture.app.state_path(Tmpfs))?);
        assert!(fixture.run("stop tmpfs --yes").is_err());
        assert!(!fixture.mac.borrow().tmp.is_empty());
    }
    Ok(())
}

#[test]
fn unverified_tmpfs_is_not_silently_forgotten_or_unmounted() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.mac.borrow_mut().fail_mount_query = true;
    assert!(fixture.run("start tmpfs").is_err());
    let path = fixture.mac.borrow().tmp.clone();
    assert!(!path.is_empty());
    assert!(exists(&fixture.app.state_path(Tmpfs))?);
    for command in [
        "status tmpfs",
        "start tmpfs",
        "stop tmpfs --yes",
        "restart tmpfs --yes",
    ] {
        assert!(fixture.run(command).is_err(), "{command}");
    }
    assert!(fixture.app.uninstall(true).is_err());
    assert_eq!(fixture.mac.borrow().tmp, path);
    fixture.mac.borrow_mut().tmp.clear();
    fixture.run("start tmpfs")?;
    fixture.run("stop tmpfs --yes")?;
    Ok(())
}

#[test]
fn legacy_apfs_state_resumes_and_keeps_the_original_format() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set("tmpfs.enabled=false\napfs.enabled=true");
    fixture.run("start apfs")?;
    let path = fixture.app.state_path(Apfs);
    let mount = fixture.mac.borrow().apfs.clone();
    let legacy = format!(
        r#"
boot = "0"
path = "{mount}"
device = "/dev/disk42"
id = "uuid"
mib = 512
pending = true
"#
    );
    fs::write(&path, &legacy)?;
    fixture.run("start apfs")?;
    let expected: toml::Table =
        toml::from_str(&legacy.replace("pending = true", "pending = false"))?;
    let actual: toml::Table = toml::from_str(&fs::read_to_string(&path)?)?;
    assert_eq!(actual, expected);
    assert_eq!(fixture.mac.borrow().images, 1);
    fs::write(&path, format!("{legacy}raw_inode = 42\n"))?;
    assert!(fixture.run("stop apfs --yes").is_err());
    assert!(fixture.mac.borrow().attached);
    Ok(())
}

#[test]
fn restart_continues_when_other_disk_is_busy_but_capacity_is_sufficient() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set("tmpfs.size='3G'\napfs.enabled=true\napfs.size='2G'");
    fixture.run("start")?;
    fixture.mac.borrow_mut().tmp_busy = true;
    fixture.set("tmpfs.size='1G'\napfs.enabled=true\napfs.size='5G'");
    assert!(fixture.run("restart --yes").is_err());
    let tmpfs = fixture.app.current(Tmpfs, "0")?.unwrap();
    let apfs = fixture.app.current(Apfs, "0")?.unwrap();
    assert_eq!((tmpfs.mib, apfs.mib), (3072, 5120));
    assert!(!apfs.needs_initialization());
    Ok(())
}

#[test]
fn elevation_replans_before_touching_either_disk() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set("apfs.enabled=true");
    fixture.run("start")?;
    fixture.app.admin = false;
    assert_eq!(fixture.run("status")?, ManageOutcome::Done);
    assert_eq!(fixture.run("restart --yes")?, ManageOutcome::NeedsAdmin);
    assert_eq!(fixture.mac.borrow().images, 1);
    assert_eq!(fixture.mac.borrow().creates, 1);
    fixture.set("apfs.enabled=false\ntmpfs.size='1G'");
    fixture.app.admin = true;
    fixture.run("restart --yes")?;
    assert!(!fixture.mac.borrow().attached);
    assert_eq!(fixture.app.current(Tmpfs, "0")?.unwrap().mib, 1024);
    Ok(())
}

#[test]
fn stop_identifies_disk_with_invalid_record() -> Result<()> {
    for kind in [Tmpfs, Apfs] {
        let mut fixture = Fixture::ready();
        fs::write(fixture.app.state_path(kind), "无效记录")?;
        let error = fixture.run("stop --yes").unwrap_err();
        assert!(error.to_string().contains(kind.name()), "{error:#}");
        assert!(format!("{error:#}").contains("Failed to parse the disk state file"));
    }
    Ok(())
}

#[test]
fn targeted_stop_ignores_unrelated_invalid_record() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set("apfs.enabled=true");
    fixture.run("start")?;
    fs::write(fixture.app.state_path(Tmpfs), "无效记录")?;
    fixture.app.admin = false;
    assert_eq!(fixture.run("status apfs")?, ManageOutcome::Done);
    assert_eq!(fixture.run("stop --yes apfs")?, ManageOutcome::Done);
    assert!(!fixture.mac.borrow().attached);
    assert!(!fixture.mac.borrow().tmp.is_empty());
    Ok(())
}

#[test]
fn tmpfs_batches_directories_and_marker_once_per_mount() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set("log_level='debug'\n[tmpfs]\ndirectories=['Cache/Chrome','Cache/Music','Cache/Chrome','下载 目录']");
    let path = format!("{}/tmpfs", fixture.app.home);
    fs::create_dir(&path)?;
    fixture.run("_auto tmpfs")?;
    fixture.run("start tmpfs")?;
    assert_eq!(fixture.mac.borrow().batches, 1);
    for sub in ["Cache", "Cache/Chrome", "Cache/Music", "下载 目录"] {
        let meta = fs::symlink_metadata(format!("{path}/{sub}"))?;
        assert!(meta.is_dir());
        assert_eq!(std::os::unix::fs::MetadataExt::mode(&meta) & 0o777, 0o700);
    }
    assert!(fs::metadata(format!("{path}/.metadata_never_index"))?.is_file());
    Ok(())
}

#[test]
fn nested_mount_point_and_empty_initialization_use_one_batch() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set(
        "[tmpfs]\nmount_point='~/nested/volume'\ndirectories=[]\nexclude_from_spotlight=false",
    );
    fixture.run("start tmpfs")?;
    assert_eq!(fixture.mac.borrow().batches, 1);
    assert!(!exists(&format!(
        "{}/.metadata_never_index",
        fixture.mac.borrow().tmp
    ))?);
    Ok(())
}

#[test]
fn retry_rejects_linked_directories_and_preserves_existing_files() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.mac.borrow_mut().no_downloads = true;
    assert!(fixture.run("start tmpfs").is_err());
    fixture.mac.borrow_mut().no_downloads = false;
    let path = fixture.mac.borrow().tmp.clone();
    let outside = fixture.dir.path().join("outside");
    fs::create_dir(&outside)?;
    let cache = format!("{path}/Cache");
    symlink(&outside, &cache)?;
    assert!(fixture.run("start tmpfs").is_err());
    assert!(!outside.join("Chrome").exists());
    assert!(
        fixture
            .app
            .current(Tmpfs, "0")?
            .unwrap()
            .needs_initialization()
    );
    fs::remove_file(cache)?;
    let marker = format!("{path}/.metadata_never_index");
    fs::write(&marker, "保留")?;
    fixture.run("start tmpfs")?;
    assert_eq!(fs::read_to_string(marker)?, "保留");
    assert_eq!(fixture.mac.borrow().creates, 1);
    assert!(
        !fixture
            .app
            .current(Tmpfs, "0")?
            .unwrap()
            .needs_initialization()
    );
    Ok(())
}
