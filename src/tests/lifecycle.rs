use super::fixture::{Fixture, MountFailure, UnmountPoint};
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
    let mut config = fixture.app.load()?;
    config.disk.auto_start = false;
    config.disk.directories = vec!["中文 名称/子目录".into(), "$(echo BAD)".into()];
    fixture.set(&config);
    fixture.run("_auto tmpfs")?;
    assert!(fixture.mac.borrow().tmp.is_empty());

    fixture.app.admin = false;
    assert_eq!(
        fixture.run("start --non-interactive")?,
        ManageOutcome::NeedsAdmin
    );
    fixture.app.admin = true;
    fixture.run("start")?;
    fixture.run("start")?;
    assert_eq!(fixture.mac.borrow().creates, 1);
    for dir in ["中文 名称/子目录", "$(echo BAD)", ".metadata_never_index"] {
        assert!(exists(&format!("{}/{dir}", config.disk.path))?);
    }

    let service = fixture.app.service_path(Tmpfs);
    fs::write(&service, "无效配置")?;
    assert!(fixture.run("status").is_err());
    assert!(fixture.run("restart --yes").is_err());
    fixture.mac.borrow_mut().tmp_busy = true;
    assert!(fixture.run("stop --yes").is_err());
    assert!(exists(&fixture.app.state_path(Tmpfs))?);
    fixture.mac.borrow_mut().tmp_busy = false;
    fixture.run("stop --non-interactive --yes")?;
    assert_eq!(fs::read_to_string(service)?, "无效配置");
    assert!(fixture.mac.borrow().tmp.is_empty());
    Ok(())
}

#[test]
fn foreign_mount_and_changed_identity_are_never_removed() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.run("start")?;
    fixture.mac.borrow_mut().boot += 1;
    assert!(fixture.run("stop --yes").is_err());
    assert!(fixture.run("start").is_err());
    fixture.mac.borrow_mut().boot -= 1;

    let path = fixture.app.state_path(Tmpfs);
    let mut record = plist::Value::from_file(&path)?;
    record
        .as_dictionary_mut()
        .unwrap()
        .insert("id".into(), "不同的挂载指纹".into());
    plist::to_file_binary(&path, &record)?;
    assert!(fixture.run("stop --yes").is_err());
    assert!(!fixture.mac.borrow().tmp.is_empty());
    Ok(())
}

#[test]
fn restart_validates_target_before_destroying_existing_data() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.run("start")?;
    let active = fixture.mac.borrow().tmp.clone();
    let preserved = format!("{active}/数据");
    fs::write(&preserved, "保留")?;

    let mut config = fixture.app.load()?;
    let busy = format!("{}/busy", fixture.app.home);
    fs::create_dir(&busy)?;
    fs::write(format!("{busy}/keep"), "保留")?;
    let linked = format!("{}/link", fixture.app.home);
    symlink(&busy, &linked)?;
    for path in [busy, format!("{linked}/sub"), format!("{active}/nested")] {
        config.disk.path = path;
        fixture.set(&config);
        assert!(fixture.run("restart --yes").is_err());
        assert_eq!(fs::read_to_string(&preserved)?, "保留");
    }
    let case_alias = active.to_lowercase();
    if case_alias != active && exists(&case_alias)? {
        config.disk.path = format!("{case_alias}/nested");
        fixture.set(&config);
        assert!(fixture.run("restart --yes").is_err());
        assert_eq!(fs::read_to_string(&preserved)?, "保留");
    }
    assert_eq!(fixture.mac.borrow().creates, 1);
    Ok(())
}

#[test]
fn initialization_retries_the_snapshot_and_restart_uses_saved_settings() -> Result<()> {
    for kind in [Tmpfs, Apfs] {
        let mut fixture = Fixture::ready();
        let mut config = fixture.app.defaults(kind)?;
        config.disk.directories = vec!["Downloads".into(), "旧目录/Cache".into()];
        let old = config.disk.path.clone();
        fixture.set(&config);

        fixture.mac.borrow_mut().no_downloads = true;
        assert!(fixture.run("start").is_err());
        assert!(fixture.run("status").is_err());
        let keep = format!("{old}/keep");
        fs::write(&keep, "保留")?;
        let initial = fixture.app.current(kind, "0")?.unwrap();
        assert!(initial.needs_initialization());

        config.disk.size = "1G".into();
        config.disk.path = format!("{old}-next");
        config.disk.directories = vec!["新目录".into()];
        config.disk.exclude_from_spotlight = false;
        fixture.set(&config);
        fixture.mac.borrow_mut().no_downloads = false;

        fixture.run("start")?;
        assert_eq!(fs::read_to_string(&keep)?, "保留");
        for entry in ["Downloads", "旧目录/Cache", ".metadata_never_index"] {
            assert!(exists(&format!("{old}/{entry}"))?);
        }
        assert!(!exists(&format!("{old}/新目录"))?);
        let completed = fixture.app.current(kind, "0")?.unwrap();
        assert!(!completed.needs_initialization());
        assert!(completed.exclude_from_spotlight);
        assert_eq!(completed.mib, initial.mib);
        let record = plist::Value::from_file(fixture.app.state_path(kind))?;
        let fields = record.as_dictionary().unwrap();
        assert_eq!(fields["kind"].as_string(), Some(kind.name()));
        assert_eq!(fields["schema_version"].as_unsigned_integer(), Some(1));
        assert!(!fields.contains_key("directories"));
        fixture.run("status")?;

        assert!(fixture.run("restart --non-interactive").is_err());
        assert_eq!(fs::read_to_string(keep)?, "保留");
        fixture.run("restart --non-interactive --yes")?;
        let started = fixture.app.current(kind, "0")?.unwrap();
        assert_eq!(
            (started.path.as_str(), started.mib),
            (config.disk.path.as_str(), 1024)
        );
        assert!(exists(&format!("{}/新目录", started.path))?);
        assert!(!exists(&format!("{}/.metadata_never_index", started.path))?);
    }
    Ok(())
}

#[test]
fn apfs_stop_queries_diskutil_once_per_check_on_fallback() -> Result<()> {
    for admin in [false, true] {
        let mut fixture = Fixture::ready();
        fixture.app.admin = admin;
        fixture.set(&fixture.app.defaults(Apfs)?);
        fixture.run("start")?;

        let confirmed = fixture.app.current(Apfs, "0")?.unwrap();
        fixture.mac.borrow_mut().changed = true;
        assert!(fixture.app.stop(Apfs, &confirmed).is_err());
        assert!(fixture.mac.borrow().attached);

        fixture.mac.borrow_mut().changed = false;
        fixture.mac.borrow_mut().diskutil_info_calls = 0;
        fixture.run("stop --yes")?;
        assert_eq!(fixture.mac.borrow().diskutil_info_calls, 2);
        assert!(!fixture.mac.borrow().attached);
    }
    Ok(())
}

#[test]
fn apfs_safety_and_no_elevation() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.app.admin = false;
    let mut config = fixture.app.defaults(Apfs)?;
    fixture.set(&config);
    fixture.run("_auto tmpfs")?;
    assert_eq!(fixture.mac.borrow().images, 0);

    assert_eq!(fixture.run("_auto apfs")?, ManageOutcome::Done);
    fixture.mac.borrow_mut().foreign = true;
    assert!(fixture.run("status").is_err());
    assert!(fixture.run("stop --yes").is_err());
    fixture.mac.borrow_mut().foreign = false;
    fixture.mac.borrow_mut().changed = true;
    assert!(fixture.run("stop --yes").is_err());
    fixture.mac.borrow_mut().changed = false;
    fixture.mac.borrow_mut().wrong_store = true;
    assert!(fixture.run("stop --yes").is_err());
    fixture.mac.borrow_mut().wrong_store = false;

    config.disk.path = format!("{}/我的 缓存", fixture.app.volumes);
    fixture.set(&config);
    assert_eq!(
        fixture.run("restart --non-interactive --yes")?,
        ManageOutcome::Done
    );
    assert_eq!(fixture.mac.borrow().apfs, config.disk.path);
    fixture.run("stop --yes")?;
    assert!(!fixture.mac.borrow().attached);
    Ok(())
}

#[test]
fn malformed_or_linked_user_records_block_detach() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set(&fixture.app.defaults(Apfs)?);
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
fn apfs_checks_minimum_before_stopping_live_volume() -> Result<()> {
    let mut fixture = Fixture::ready();
    let mut config = fixture.app.defaults(Apfs)?;
    config.disk.size = "9M".into();
    fixture.set(&config);
    fixture.run("start")?;
    let keep = format!("{}/keep", config.disk.path);
    fs::write(&keep, "保留")?;
    for size in ["1M", "8m"] {
        config.disk.size = size.into();
        fixture.set(&config);
        assert!(fixture.run("restart --yes").is_err());
        assert_eq!(fs::read_to_string(&keep)?, "保留");
    }
    assert_eq!(fixture.mac.borrow().images, 1);
    fixture.run("stop --yes")?;
    Ok(())
}

#[test]
fn apfs_rechecks_image_before_rolling_back_attach() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set(&fixture.app.defaults(Apfs)?);
    fixture.mac.borrow_mut().info_failures = 1;
    assert!(fixture.run("start").is_err());
    assert!(!fixture.mac.borrow().attached);
    assert!(!exists(&fixture.app.state_path(Apfs))?);
    fixture.run("start")?;
    assert!(fixture.mac.borrow().attached);
    Ok(())
}

#[test]
fn interrupted_attach_blocks_new_disks_until_safe_cleanup() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set(&fixture.app.defaults(Apfs)?);
    fixture.mac.borrow_mut().info_failures = 2;
    assert!(fixture.run("start").is_err());
    assert!(fixture.mac.borrow().attached);
    assert!(exists(&fixture.app.state_path(Apfs))?);
    assert!(fixture.run("status").is_err());
    assert!(fixture.run("start").is_err());
    assert!(fixture.run("restart --yes").is_err());
    assert_eq!(fixture.mac.borrow().images, 1);

    fixture.set(&fixture.app.defaults(Tmpfs)?);
    assert!(fixture.run("start").is_err());
    assert_eq!(fixture.mac.borrow().creates, 0);
    fixture.mac.borrow_mut().foreign = true;
    assert!(fixture.run("stop --yes").is_err());
    fixture.mac.borrow_mut().foreign = false;
    fixture.mac.borrow_mut().apfs = "已有分区".into();
    assert!(fixture.run("stop --yes").is_err());
    fixture.mac.borrow_mut().apfs.clear();
    fixture.run("stop --yes")?;
    assert!(!fixture.mac.borrow().attached);
    assert!(!exists(&fixture.app.state_path(Apfs))?);
    Ok(())
}

#[test]
fn interrupted_attach_does_not_detach_reused_device_number() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set(&fixture.app.defaults(Apfs)?);
    fixture.mac.borrow_mut().info_failures = 2;
    assert!(fixture.run("start").is_err());
    let node = fixture.dir.path().join("dev/disk42");
    fs::rename(&node, node.with_extension("old"))?;
    fs::File::create_new(&node)?;
    assert!(fixture.run("stop --yes").is_err());
    assert!(fixture.mac.borrow().attached);
    Ok(())
}

#[test]
fn failed_tmpfs_mount_releases_unused_path() -> Result<()> {
    let mut fixture = Fixture::ready();
    let path = fixture.app.load()?.disk.path;
    fixture.mac.borrow_mut().mount_failure = Some(MountFailure::BeforeMount);
    assert!(fixture.run("start").is_err());
    assert!(!exists(&fixture.app.state_path(Tmpfs))?);
    assert!(!exists(&path)?);
    fixture.mac.borrow_mut().mount_failure = None;
    fixture.run("start")?;
    fixture.run("stop --yes")?;
    Ok(())
}

#[test]
fn failed_tmpfs_command_keeps_unconfirmed_mount() -> Result<()> {
    for query_fails in [false, true] {
        let mut fixture = Fixture::ready();
        fixture.mac.borrow_mut().mount_failure = Some(MountFailure::AfterMount);
        fixture.mac.borrow_mut().fail_mount_query = query_fails;
        assert!(fixture.run("start").is_err());
        assert!(exists(&fixture.app.state_path(Tmpfs))?);
        assert!(fixture.run("stop --yes").is_err());
        assert!(!fixture.mac.borrow().tmp.is_empty());
    }
    Ok(())
}

#[test]
fn unverified_tmpfs_is_not_silently_forgotten_or_unmounted() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.mac.borrow_mut().fail_mount_query = true;
    assert!(fixture.run("start").is_err());
    let path = fixture.mac.borrow().tmp.clone();
    assert!(!path.is_empty());
    assert!(exists(&fixture.app.state_path(Tmpfs))?);
    for command in ["status", "start", "stop --yes", "restart --yes"] {
        assert!(fixture.run(command).is_err(), "{command}");
    }
    assert_eq!(fixture.mac.borrow().tmp, path);
    fixture.mac.borrow_mut().tmp.clear();
    fixture.run("start")?;
    fixture.run("stop --yes")?;
    Ok(())
}

#[test]
fn conflicting_records_block_lifecycle_commands() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.run("start")?;
    let apfs = fixture.app.defaults(Apfs)?;
    fixture.app.create(Apfs, &apfs.disk, "0")?;
    assert!(fixture.app.live("0").is_err());
    for command in ["status", "start", "stop --yes", "restart --yes"] {
        assert!(fixture.run(command).is_err(), "{command}");
    }
    assert!(fixture.mac.borrow().attached);
    assert!(!fixture.mac.borrow().tmp.is_empty());
    Ok(())
}

#[test]
fn unrelated_invalid_record_blocks_stop() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.set(&fixture.app.defaults(Apfs)?);
    fixture.run("start")?;
    fs::write(fixture.app.state_path(Tmpfs), "损坏记录")?;
    assert!(fixture.run("status").is_err());
    assert!(fixture.run("stop --yes").is_err());
    assert!(fixture.mac.borrow().attached);
    Ok(())
}

#[test]
fn tmpfs_cleanup_only_removes_its_empty_mount_point() -> Result<()> {
    let mut fixture = Fixture::ready();
    let path = fixture.app.load()?.disk.path;
    fs::create_dir(&path)?;
    fixture.run("start")?;
    fixture.run("stop --yes")?;
    assert!(exists(&path)?);
    fs::remove_dir(&path)?;

    fixture.run("start")?;
    fixture.run("stop --yes")?;
    assert!(!exists(&path)?);

    fixture.run("start")?;
    fixture.mac.borrow_mut().unmount = Some(UnmountPoint::Replace);
    fixture.run("stop --yes")?;
    assert!(exists(&path)?);
    assert!(exists(&format!("{path}.old"))?);
    fs::remove_dir(&path)?;

    fixture.run("start")?;
    fixture.mac.borrow_mut().unmount = Some(UnmountPoint::Populate);
    fixture.run("stop --yes")?;
    assert_eq!(fs::read_to_string(format!("{path}/data"))?, "keep");
    fs::remove_file(format!("{path}/data"))?;
    fs::remove_dir(&path)?;

    fixture.run("start")?;
    fixture.mac.borrow_mut().unmount = Some(UnmountPoint::File);
    fixture.run("stop --yes")?;
    assert_eq!(fs::read_to_string(path)?, "keep");
    Ok(())
}

#[test]
fn tmpfs_batches_directories_and_marker_once_per_mount() -> Result<()> {
    let mut fixture = Fixture::ready();
    let mut config = fixture.app.load()?;
    config.disk.directories = vec![
        "Cache/Chrome".into(),
        "Cache/Music".into(),
        "下载 目录".into(),
    ];
    fixture.set(&config);
    fixture.run("_auto tmpfs")?;
    fixture.run("start")?;
    assert_eq!(fixture.mac.borrow().batches, 1);
    for sub in ["Cache", "Cache/Chrome", "Cache/Music", "下载 目录"] {
        let meta = fs::symlink_metadata(format!("{}/{sub}", config.disk.path))?;
        assert!(meta.is_dir());
        assert_eq!(std::os::unix::fs::MetadataExt::mode(&meta) & 0o777, 0o700);
    }
    assert!(fs::metadata(format!("{}/.metadata_never_index", config.disk.path))?.is_file());
    Ok(())
}

#[test]
fn nested_mount_point_keeps_parent_and_skips_empty_initialization() -> Result<()> {
    let mut fixture = Fixture::ready();
    let mut config = fixture.app.load()?;
    let parent = format!("{}/nested", fixture.app.home);
    config.disk.path = format!("{parent}/volume");
    config.disk.exclude_from_spotlight = false;
    fixture.set(&config);
    fixture.run("start")?;
    assert_eq!(fixture.mac.borrow().batches, 1);
    assert!(!exists(&format!(
        "{}/.metadata_never_index",
        config.disk.path
    ))?);
    fixture.run("stop --yes")?;
    assert!(!exists(&config.disk.path)?);
    assert!(exists(&parent)?);
    Ok(())
}

#[test]
fn retry_rejects_linked_directories_and_preserves_existing_files() -> Result<()> {
    let mut fixture = Fixture::ready();
    let mut config = fixture.app.load()?;
    config.disk.directories = vec!["Downloads".into(), "Cache/Chrome".into()];
    fixture.set(&config);

    fixture.mac.borrow_mut().no_downloads = true;
    assert!(fixture.run("start").is_err());
    fixture.mac.borrow_mut().no_downloads = false;
    let path = &config.disk.path;
    let outside = fixture.dir.path().join("outside");
    fs::create_dir(&outside)?;
    let cache = format!("{path}/Cache");
    symlink(&outside, &cache)?;
    assert!(fixture.run("start").is_err());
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
    fixture.run("start")?;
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

#[test]
fn status_and_start_report_interrupted_deployment_but_stop_can_proceed() -> Result<()> {
    let mut fixture = Fixture::ready();
    fixture.run("start")?;
    let path = format!("{}/deployment.plist", fixture.app.base);
    fs::write(&path, "部署回滚记录")?;
    for command in ["status", "start", "_auto tmpfs", "restart --yes"] {
        assert!(fixture.run(command).is_err(), "{command}");
    }
    fixture.run("stop --yes")?;
    assert!(exists(&path)?);
    assert!(fixture.mac.borrow().tmp.is_empty());
    Ok(())
}

#[test]
fn stopped_status_checks_service_health_without_repairing() -> Result<()> {
    let mut fixture = Fixture::ready();
    assert_eq!(fixture.run("status")?, ManageOutcome::Done);
    fixture.mac.borrow_mut().loaded.clear();
    assert!(fixture.run("status").is_err());
    fixture.mac.borrow_mut().disabled = true;
    assert_eq!(fixture.run("status")?, ManageOutcome::Done);
    fixture.mac.borrow_mut().disabled = false;

    fixture.set(&fixture.app.defaults(Apfs)?);
    fixture.mac.borrow_mut().offline = true;
    assert_eq!(fixture.run("status")?, ManageOutcome::Done);
    assert_eq!(
        (fixture.mac.borrow().creates, fixture.mac.borrow().images),
        (0, 0)
    );
    Ok(())
}
