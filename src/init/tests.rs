use super::*;
use crate::{
    args::{self, Command},
    tests::fixture::{Fixture, MountFailure},
};

fn options(extra: &[&str]) -> Options {
    let args = [&["init", "--non-interactive"][..], extra].concat();
    let Command::Init(opts) = args::parse(&args).unwrap() else {
        panic!()
    };
    opts
}

fn configure(f: &mut Fixture, extra: &[&str]) -> Result<()> {
    let s = f.app.init_snapshot()?;
    if let Some(proposal) = f.app.plan(&s, &options(extra))? {
        fs::create_dir_all(&f.app.base)?;
        let _lock = f.app.lock()?;
        let now = f.app.init_snapshot()?;
        f.app.apply_proposal(&now, &proposal)?;
    }
    Ok(())
}

#[test]
fn install_delay_apply_and_switch_backends() -> Result<()> {
    let mut f = Fixture::new();
    configure(&mut f, &["--auto-start", "off", "--directory", "cache"])?;
    assert_eq!(f.mac.borrow().creates, 1);
    assert!(!f.app.load()?.disk.auto_start);
    let tmp = f.mac.borrow().tmp.clone();
    assert!(fs::exists(format!("{tmp}/cache"))?);
    configure(&mut f, &["--size", "2G", "--directory", "新目录"])?;
    assert!(fs::exists(format!("{tmp}/cache"))?);
    assert!(fs::exists(format!("{tmp}/新目录"))?);
    assert_eq!(f.app.init_snapshot()?.live.unwrap().state.mib, 512);
    assert_eq!(f.app.load()?.disk.mib, 2048);
    assert!(configure(&mut f, &["--apply"]).is_err());
    configure(&mut f, &["--apply", "--yes"])?;
    assert_eq!(f.app.init_snapshot()?.live.unwrap().state.mib, 2048);
    assert!(configure(&mut f, &["--type", "apfs"]).is_err());
    configure(&mut f, &["--type", "apfs", "--apply", "--yes"])?;
    let c = f.app.load()?;
    assert_eq!(c.kind, DiskKind::Apfs);
    assert_eq!(c.disk.directories, ["新目录"]);
    assert!(!c.disk.auto_start);
    assert_eq!(f.mac.borrow().loaded.len(), 1);
    f.run("stop --yes")?;
    configure(
        &mut f,
        &[
            "--type",
            "tmpfs",
            "--clear-directories",
            "--auto-start",
            "on",
        ],
    )?;
    assert!(f.app.init_snapshot()?.live.is_none());
    assert!(f.app.load()?.disk.directories.is_empty());
    uninstall(&f.app, true, true)?;
    assert!(!exists(&f.app.base)?);
    Ok(())
}

#[test]
fn stale_consent_and_busy_disk_never_publish_new_settings() -> Result<()> {
    let mut f = Fixture::new();
    configure(&mut f, &[])?;
    let old = f.app.init_snapshot()?;
    let proposal = f
        .app
        .plan(&old, &options(&["--size", "4G", "--apply", "--yes"]))?
        .unwrap();
    f.mac.borrow_mut().tmp_busy = true;
    assert!(f.app.apply_proposal(&old, &proposal).is_err());
    assert_eq!(f.app.load()?.disk.size, "auto");
    assert!(uninstall(&f.app, true, true).is_err());
    assert!(exists(&f.app.binary())?);
    f.mac.borrow_mut().tmp_busy = false;
    configure(&mut f, &["--log-level", "info"])?;
    assert!(
        f.app
            .apply_proposal(&f.app.init_snapshot()?, &proposal)
            .is_err()
    );
    assert_eq!(f.mac.borrow().creates, 1);
    assert_eq!(f.app.load()?.level.name(), "info");
    Ok(())
}

#[test]
fn committed_settings_survive_mount_failure() -> Result<()> {
    let mut f = Fixture::new();
    configure(&mut f, &[])?;
    f.mac.borrow_mut().mount_failure = Some(MountFailure::BeforeMount);
    assert!(configure(&mut f, &["--size", "2G", "--apply", "--yes"]).is_err());
    assert_eq!(f.app.load()?.disk.size, "2G");
    assert!(f.app.init_snapshot()?.live.is_none());
    f.mac.borrow_mut().mount_failure = None;
    f.run("start")?;
    assert_eq!(f.app.init_snapshot()?.live.unwrap().state.mib, 2048);
    Ok(())
}

#[test]
fn deployment_failure_restores_old_service_and_recreates_empty_disk() -> Result<()> {
    let mut f = Fixture::new();
    configure(&mut f, &[])?;
    f.mac.borrow_mut().fail_gui = true;
    assert!(configure(&mut f, &["--type", "apfs", "--apply", "--yes"]).is_err());
    assert_eq!(f.app.load()?.kind, DiskKind::Tmpfs);
    assert_eq!(f.app.init_snapshot()?.live.unwrap().kind, DiskKind::Tmpfs);
    assert_eq!(f.mac.borrow().creates, 2);
    Ok(())
}

#[test]
fn legacy_and_corrupt_config_are_not_reset_by_scripts() -> Result<()> {
    let mut f = Fixture::new();
    fs::create_dir_all(&f.app.base)?;
    let legacy = format!("{}/config.toml", f.app.base);
    fs::write(&legacy, b"")?;
    assert!(configure(&mut f, &[]).is_err());
    fs::remove_file(legacy)?;
    configure(&mut f, &[])?;
    fs::write(f.app.service_path(DiskKind::Tmpfs), b"damaged")?;
    assert!(configure(&mut f, &[]).is_err());
    f.run("stop --yes")?;
    assert!(configure(&mut f, &[]).is_err());
    assert!(uninstall(&f.app, true, true).is_err());
    assert!(exists(&f.app.binary())?);
    Ok(())
}

#[test]
fn upgrade_only_and_missing_binary_repair_preserve_stopped_disk() -> Result<()> {
    let mut f = Fixture::new();
    configure(&mut f, &[])?;
    f.run("stop --yes")?;
    fs::remove_file(f.app.binary())?;
    assert!(configure(&mut f, &["--size", "4G"]).is_err());
    configure(&mut f, &[])?;
    assert!(exists(&f.app.binary())?);
    assert!(f.app.init_snapshot()?.live.is_none());
    assert_eq!(f.app.load()?.disk.size, "auto");
    Ok(())
}

#[test]
fn reject_downgrade_and_update_older_release_without_remounting() -> Result<()> {
    for backend in ["tmpfs", "apfs"] {
        let mut f = Fixture::new();
        configure(&mut f, &["--type", backend])?;
        let before = f.app.init_snapshot()?;
        f.mac.borrow_mut().version = Some("9.0.0".into());
        assert!(configure(&mut f, &[]).is_err());
        f.mac.borrow_mut().version = Some("2.0.0-beta.1".into());
        assert!(configure(&mut f, &["--size", "3G"]).is_err());
        configure(&mut f, &[])?;
        let after = f.app.init_snapshot()?;
        assert_eq!(before.live, after.live);
        assert_eq!(before.config, after.config);
        assert_eq!(f.mac.borrow().creates + f.mac.borrow().images, 1);
    }
    Ok(())
}

#[test]
fn confirmation_cannot_authorize_a_different_mount() -> Result<()> {
    let mut f = Fixture::new();
    configure(&mut f, &[])?;
    let old = f.app.init_snapshot()?;
    let proposal = f
        .app
        .plan(&old, &options(&["--size", "4G", "--apply", "--yes"]))?
        .unwrap();
    f.run("restart --yes")?;
    let now = f.app.init_snapshot()?;
    assert_ne!(old.live, now.live);
    assert!(f.app.apply_proposal(&now, &proposal).is_err());
    assert_eq!(f.mac.borrow().creates, 2);
    Ok(())
}

#[test]
fn install_defaults_fall_back_and_existing_conflicts_do_not_claim_ownership() -> Result<()> {
    let mut f = Fixture::new();
    f.app.tmpfs = false;
    assert!(configure(&mut f, &["--type", "tmpfs"]).is_err());
    assert!(!exists(&f.app.base)?);
    configure(&mut f, &[])?;
    assert_eq!(f.app.load()?.kind, DiskKind::Apfs);
    let mut f = Fixture::new();
    let path = format!("{}/Ramdisk", f.app.home);
    fs::create_dir(&path)?;
    fs::write(format!("{path}/important"), "保留")?;
    assert!(configure(&mut f, &[]).is_err());
    assert!(!exists(&format!("{}/owner.uid", f.app.base))?);
    assert_eq!(fs::read_to_string(format!("{path}/important"))?, "保留");
    Ok(())
}

#[test]
fn repair_requires_verified_registration_and_preserves_live_disk() -> Result<()> {
    let mut f = Fixture::new();
    configure(&mut f, &["--type", "apfs"])?;
    let path = f.app.service_path(DiskKind::Apfs);
    fs::write(&path, b"broken")?;
    let before = f.app.init_snapshot()?;
    assert_eq!(before.service.as_ref().map(|v| v.0), Some(DiskKind::Apfs));
    assert!(before.config.is_none());
    let mut config = f.app.defaults(DiskKind::Apfs)?;
    config.disk.size = "512M".into();
    let repair = Proposal::new(&before, &config, false);
    f.app.apply_proposal(&before, &repair)?;
    assert_eq!(f.app.load()?, config);
    assert_eq!(f.app.init_snapshot()?.live, before.live);
    atomic(&path, b"unknown", 0o644)?;
    f.mac.borrow_mut().loaded.clear();
    assert!(f.app.preflight_deploy(&config, false).is_err());
    assert_eq!(fs::read(path)?, b"unknown");
    Ok(())
}

#[test]
fn absent_record_cannot_orphan_a_mounted_disk() -> Result<()> {
    for backend in ["tmpfs", "apfs"] {
        let mut f = Fixture::new();
        configure(&mut f, &["--type", backend])?;
        let config = f.app.load()?;
        fs::remove_file(f.app.state_path(config.kind))?;
        assert!(f.run("status").is_err());
        assert!(f.run("stop --yes").is_err());
        assert!(uninstall(&f.app, true, true).is_err());
        assert!(configure(&mut f, &["--type", "apfs", "--name", "New"]).is_err());
        assert!(exists(&f.app.binary())?);
        assert_eq!(f.app.load()?, config);
        assert_eq!(f.mac.borrow().creates + f.mac.borrow().images, 1);
    }
    Ok(())
}

#[test]
fn queued_launch_request_cannot_mount_an_edited_disk() -> Result<()> {
    let mut f = Fixture::new();
    configure(&mut f, &[])?;
    let stale = f.app.load()?;
    f.run("stop --yes")?;
    configure(&mut f, &["--size", "4G"])?;
    f.app.auto_start(&stale)?;
    assert!(f.mac.borrow().tmp.is_empty());
    f.app.auto_start(&f.app.load()?)?;
    assert_eq!(f.app.init_snapshot()?.live.unwrap().state.mib, 4096);
    Ok(())
}

#[test]
fn upgrade_with_missing_or_broken_definition_never_reconfigures() -> Result<()> {
    for missing in [true, false] {
        let mut f = Fixture::new();
        configure(&mut f, &[])?;
        let path = f.app.service_path(DiskKind::Tmpfs);
        if missing {
            fs::remove_file(&path)?;
        } else {
            fs::write(&path, b"broken")?;
        }
        f.mac.borrow_mut().version = Some("2.0.0-beta.1".into());
        let before = f.app.init_snapshot()?;
        let attempted = Proposal::new(&before, &f.app.defaults(DiskKind::Apfs)?, true);
        assert!(f.app.apply_proposal(&before, &attempted).is_err());
        configure(&mut f, &[])?;
        let after = f.app.init_snapshot()?;
        assert_eq!(before.live, after.live);
        assert_eq!(before.service, after.service);
        assert_eq!(f.mac.borrow().creates, 1);
    }
    Ok(())
}

#[test]
fn damaged_stopped_service_with_known_identity_can_be_repaired() -> Result<()> {
    let mut f = Fixture::new();
    configure(&mut f, &[])?;
    f.run("stop --yes")?;
    f.mac.borrow_mut().loaded.clear();
    let path = f.app.service_path(DiskKind::Tmpfs);
    fs::write(&path, b"broken")?;
    assert!(configure(&mut f, &[]).is_err());
    let before = f.app.init_snapshot()?;
    let config = f.app.defaults(DiskKind::Tmpfs)?;
    f.app
        .apply_proposal(&before, &Proposal::new(&before, &config, false))?;
    assert_eq!(f.app.load()?, config);
    assert!(f.app.init_snapshot()?.live.is_none());
    Ok(())
}

#[test]
fn nested_new_mount_point_is_rejected_before_stopping() -> Result<()> {
    let mut f = Fixture::new();
    configure(&mut f, &[])?;
    let before = f.app.init_snapshot()?;
    let nested = format!("{}/nested", f.app.load()?.disk.path);
    assert!(configure(&mut f, &["--mount-point", &nested, "--apply", "--yes"]).is_err());
    assert_eq!(before.live, f.app.init_snapshot()?.live);
    assert_eq!(f.mac.borrow().creates, 1);
    Ok(())
}

#[test]
fn unselected_backend_logs_are_never_adopted() -> Result<()> {
    let mut f = Fixture::new();
    configure(&mut f, &[])?;
    let log = format!("{}/Library/Logs/com.saberwang8023.ramdisk.log", f.app.home);
    fs::create_dir_all(std::path::Path::new(&log).parent().unwrap())?;
    fs::write(&log, b"other")?;
    assert!(configure(&mut f, &["--type", "apfs", "--apply", "--yes"]).is_err());
    assert_eq!(f.app.load()?.kind, DiskKind::Tmpfs);
    uninstall(&f.app, true, true)?;
    assert_eq!(fs::read(log)?, b"other");
    Ok(())
}

#[test]
fn interrupted_rebuild_retains_the_last_confirmed_step_and_original_identity() -> Result<()> {
    for (interrupt, stage) in [("/sbin/umount", "preparing-stop"), ("bootout", "stopped")] {
        let mut f = Fixture::new();
        configure(&mut f, &[])?;
        let old = f.app.init_snapshot()?;
        let LiveDisk { kind, state } = old.live.unwrap();
        let previous = std::mem::replace(&mut f.app.mock, Box::new(|_, _, _| unreachable!()));
        f.app.mock = Box::new(move |account, program, args| {
            if program == interrupt || args.first() == Some(&interrupt) {
                panic!("模拟进程在部署期间中断");
            }
            previous(account, program, args)
        });
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            configure(&mut f, &["--size", "1G", "--apply", "--yes"])
        }));
        assert!(outcome.is_err());
        let record = plist::Value::from_file(format!("{}/deployment.plist", f.app.base))?;
        let record = record.as_dictionary().unwrap();
        assert_eq!(record["Stage"].as_string(), Some(stage));
        assert_eq!(record["PreviousDisk"], state.backup(kind)?);
        assert!(f.app.check_deployment().is_err());
        assert!(f.run("status").is_err());
        assert!(configure(&mut f, &[]).is_err());
        assert_eq!(f.mac.borrow().tmp.is_empty(), stage == "stopped");
    }
    Ok(())
}

#[test]
fn stopped_upgrade_keeps_services_and_disabled_preference() -> Result<()> {
    for backend in ["tmpfs", "apfs"] {
        let mut f = Fixture::new();
        configure(&mut f, &["--type", backend, "--auto-start", "off"])?;
        f.run("stop --yes")?;
        f.mac.borrow_mut().loaded.clear();
        f.mac.borrow_mut().disabled = true;
        f.mac.borrow_mut().version = Some("2.0.0-beta.2".into());
        let before = f.app.init_snapshot()?;
        configure(&mut f, &[])?;
        let after = f.app.init_snapshot()?;
        assert_eq!(before.service, after.service);
        assert!(after.live.is_none());
        assert!(f.mac.borrow().loaded.is_empty() && f.mac.borrow().disabled);
    }
    Ok(())
}
