use super::fixture::{Fixture, Logout};
use crate::{
    config::digest,
    system::{VERSION, atomic, exists, protected_file},
};
use anyhow::Result;
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

#[test]
fn service_registration_rolls_back_and_preserves_config() -> Result<()> {
    let fixture = Fixture::new();
    fixture.mac.borrow_mut().fail_gui = true;
    assert!(fixture.app.install().is_err());
    assert!(fixture.mac.borrow().loaded.is_empty() && !exists(&fixture.app.binary())?);
    fixture.app.install()?;
    assert_eq!(fixture.mac.borrow().loaded.len(), 2);
    fixture.set("log_level='debug'");
    atomic(&fixture.app.binary(), b"old", 0o755)?;
    fixture.mac.borrow_mut().fail_gui = true;
    assert!(fixture.app.install().is_err());
    assert_eq!(fs::read(fixture.app.binary())?, b"old");
    assert_eq!(fixture.mac.borrow().loaded.len(), 2);
    fixture.app.uninstall(false)?;
    assert_eq!(fixture.app.raw()?, b"log_level='debug'");
    fixture.mac.borrow_mut().offline = true;
    fixture.app.install()?;
    assert_eq!(fixture.mac.borrow().loaded.len(), 1);
    let extra = format!("{}/user/keep", fixture.app.base);
    fs::write(&extra, "保留")?;
    assert!(fixture.app.uninstall(true).is_err());
    assert!(Path::new(&extra).exists() && exists(&fixture.app.config_path())?);
    fs::remove_file(extra)?;
    fixture.app.uninstall(true)?;
    assert!(!exists(&fixture.app.base)?);
    Ok(())
}

#[test]
fn logout_during_upgrade_defers_only_the_gui_service() -> Result<()> {
    for logout in [
        Logout::AfterBootout,
        Logout::DuringBootout,
        Logout::DuringBootstrap,
    ] {
        let fixture = Fixture::new();
        fixture.app.install()?;
        atomic(&fixture.app.binary(), b"old", 0o755)?;
        fixture.mac.borrow_mut().logout = Some(logout);
        fixture.app.install()?;
        assert_ne!(fs::read(fixture.app.binary())?, b"old");
        let mac = fixture.mac.borrow();
        assert!(mac.offline);
        assert_eq!(mac.loaded.len(), 1);
        assert!(mac.loaded.iter().any(|key| key.starts_with("system/")));
        assert!(exists(&format!(
            "{}/Library/LaunchAgents/com.saberwang8023.ramdisk.plist",
            fixture.app.home
        ))?);
    }
    Ok(())
}

#[test]
fn rollback_after_logout_restores_the_system_service_and_reports_the_deployment_error() -> Result<()>
{
    let fixture = Fixture::new();
    fixture.app.install()?;
    atomic(&fixture.app.binary(), b"old", 0o755)?;
    let version = format!("{}/version", fixture.app.base);
    fs::set_permissions(&version, fs::Permissions::from_mode(0o666))?;
    fixture.mac.borrow_mut().logout = Some(Logout::AfterBootout);

    let error = fixture.app.install().unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains(&version), "{message}");
    assert!(!message.contains("Rollback was incomplete"), "{message}");
    assert_eq!(fs::read(fixture.app.binary())?, b"old");
    let mac = fixture.mac.borrow();
    assert!(mac.offline);
    assert_eq!(mac.loaded.len(), 1);
    assert!(mac.loaded.iter().any(|key| key.starts_with("system/")));
    Ok(())
}

#[test]
fn installation_rejects_unowned_directory_and_conflicting_service() -> Result<()> {
    let fixture = Fixture::new();
    fs::create_dir(&fixture.app.base)?;
    let other = format!("{}/unknown", fixture.app.base);
    fs::write(&other, "保留")?;
    assert!(fixture.app.install().is_err());
    assert_eq!(fs::read_to_string(&other)?, "保留");
    fs::remove_file(other)?;
    let plist = format!(
        "{}/LaunchDaemons/com.saberwang8023.ramdisk.plist",
        fixture.app.library
    );
    fs::write(&plist, "已有服务")?;
    assert!(fixture.app.install().is_err());
    assert_eq!(fs::read_to_string(plist)?, "已有服务");
    assert!(!exists(&fixture.app.binary())?);
    Ok(())
}

#[test]
fn damaged_config_can_be_repaired_after_reinstall() -> Result<()> {
    let fixture = Fixture::new();
    fixture.app.install()?;
    fixture.set("broken");
    fixture.app.uninstall(false)?;
    fixture.app.install()?;
    assert!(fixture.mac.borrow().loaded.is_empty());
    protected_file(&fixture.app.binary())?;
    assert_eq!(
        fs::read_to_string(format!("{}/version", fixture.app.base))?,
        VERSION
    );
    assert_eq!(fixture.app.raw()?, b"broken");
    fixture
        .app
        .save(&digest(b"broken"), fixture.app.template().as_bytes())?;
    assert_eq!(
        fs::read(format!("{}.invalid", fixture.app.config_path()))?,
        b"broken"
    );
    fixture.app.install()?;
    assert_eq!(fixture.mac.borrow().loaded.len(), 2);
    fixture.app.uninstall(false)?;
    fs::set_permissions(fixture.app.config_path(), fs::Permissions::from_mode(0o666))?;
    assert!(fixture.app.install().is_err());
    assert!(!exists(&fixture.app.binary())?);
    Ok(())
}

#[test]
fn service_query_failure_preserves_installed_files_and_loaded_services() -> Result<()> {
    let fixture = Fixture::new();
    fixture.app.install()?;
    fixture.mac.borrow_mut().fail_gui_query = true;
    assert!(fixture.app.uninstall(false).is_err());
    assert!(exists(&fixture.app.binary())?);
    assert_eq!(fixture.mac.borrow().loaded.len(), 2);
    assert!(fixture.app.install().is_err());
    assert_eq!(fixture.mac.borrow().loaded.len(), 2);
    fixture.mac.borrow_mut().fail_gui_query = false;
    fixture.app.uninstall(false)?;
    Ok(())
}

#[test]
fn batch_rejects_unsafe_targets_and_reports_partial_replacement() -> Result<()> {
    use crate::system::atomic_batch;
    let dir = tempfile::tempdir()?;
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    fs::write(&first, "旧文件")?;
    std::os::unix::fs::symlink(&first, &second)?;
    let files: [(&str, &[u8], u32); 2] = [
        (first.to_str().unwrap(), b"first", 0o755),
        (second.to_str().unwrap(), b"second", 0o644),
    ];
    assert!(atomic_batch(&files, || panic!("不应替换文件")).is_err());
    assert_eq!(fs::read_to_string(&first)?, "旧文件");
    fs::remove_file(&second)?;
    let mut count = 0;
    // 第二次重命名前制造路径冲突，验证回滚范围及临时文件清理。
    let result = atomic_batch(&files, || {
        count += 1;
        fs::create_dir(&second).unwrap();
    });
    assert!(result.is_err());
    assert_eq!(count, 1);
    assert_eq!(fs::read(&first)?, b"first");
    assert_eq!(first.metadata()?.permissions().mode() & 0o777, 0o755);
    assert!(second.is_dir());
    assert_eq!(fs::read_dir(dir.path())?.count(), 2);
    Ok(())
}
