use super::fixture::{Fixture, Logout};
use crate::{
    disk::DiskKind::{Apfs, Tmpfs},
    system::{RunAs, atomic, exists, uid},
};
use anyhow::{Result, bail};
use std::{
    cell::RefCell,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::MetadataExt,
    rc::Rc,
};

fn own(fixture: &Fixture) -> Result<()> {
    fs::create_dir(&fixture.app.base)?;
    atomic(
        &format!("{}/owner.uid", fixture.app.base),
        uid().to_string().as_bytes(),
        0o644,
    )
}

fn watch_launchctl(fixture: &mut Fixture, observe: impl Fn(&[&str]) -> Result<()> + 'static) {
    let previous = std::mem::replace(&mut fixture.app.mock, Box::new(|_, _, _| unreachable!()));
    fixture.app.mock = Box::new(move |as_user: RunAs, command, args| {
        if command == "/bin/launchctl" {
            observe(args)?;
        }
        previous(as_user, command, args)
    });
}

#[test]
fn service_registration_suppresses_startup_during_install_edit_and_switch() -> Result<()> {
    let mut fixture = Fixture::new();
    own(&fixture)?;
    let registrations = Rc::new(RefCell::new(Vec::new()));
    let observed = registrations.clone();
    watch_launchctl(&mut fixture, move |args| {
        if let ["bootstrap", domain, path] = args {
            let definition = plist::Value::from_file(path)?;
            assert_eq!(
                definition.as_dictionary().unwrap()["RunAtLoad"].as_boolean(),
                Some(false)
            );
            observed.borrow_mut().push(domain.to_string());
        }
        Ok(())
    });

    let mut tmpfs = fixture.app.defaults(Tmpfs)?;
    fixture.app.deploy(&tmpfs, true, true)?;
    assert_eq!(fixture.app.load()?, tmpfs);
    tmpfs.disk.auto_start = false;
    // 长得像选项的目录名仍是普通参数值。
    tmpfs.disk.directories = vec!["--type".into(), "--schema-version".into()];
    fixture.app.deploy(&tmpfs, false, false)?;
    assert_eq!(fixture.app.load()?, tmpfs);
    tmpfs.disk.auto_start = true;
    fixture.app.deploy(&tmpfs, false, false)?;
    assert_eq!(fixture.app.load()?, tmpfs);

    let apfs = fixture.app.defaults(Apfs)?;
    fixture.app.deploy(&apfs, false, false)?;
    assert_eq!(fixture.app.load()?, apfs);
    assert!(!exists(&fixture.app.service_path(Tmpfs))?);
    assert!(!fixture.app.service_loaded(Tmpfs)?);
    assert!(fixture.app.service_loaded(Apfs)?);
    assert_eq!(
        *registrations.borrow(),
        [
            "system",
            "system",
            "system",
            &format!("gui/{}", fixture.app.uid)
        ]
    );
    assert!(fixture.mac.borrow().tmp.is_empty() && fixture.mac.borrow().apfs.is_empty());
    fixture.app.check_deployment()?;
    Ok(())
}

#[test]
fn binary_only_upgrade_preserves_service_files_and_registration() -> Result<()> {
    for kind in [Tmpfs, Apfs] {
        let mut fixture = Fixture::ready();
        let config = fixture.app.defaults(kind)?;
        fixture.set(&config);
        let path = fixture.app.service_path(kind);
        let old_plist = fs::read(&path)?;
        let inode = fs::metadata(&path)?.ino();
        atomic(&fixture.app.binary(), b"old", 0o755)?;
        fixture.mac.borrow_mut().disabled = true;
        watch_launchctl(&mut fixture, |args| {
            assert!(matches!(args, ["print", _]));
            Ok(())
        });
        fixture.app.deploy(&config, true, false)?;
        assert_ne!(fs::read(fixture.app.binary())?, b"old");
        assert_eq!(fs::metadata(&path)?.ino(), inode);
        assert_eq!(fs::read(path)?, old_plist);
        assert!(fixture.app.service_loaded(kind)?);
        fixture.app.check_deployment()?;
    }
    Ok(())
}

#[test]
fn disabled_or_offline_services_stay_unloaded_and_missing_enabled_services_are_repaired()
-> Result<()> {
    let fixture = Fixture::ready();
    atomic(&fixture.app.binary(), b"installed", 0o755)?;
    fixture.mac.borrow_mut().loaded.clear();
    fixture.mac.borrow_mut().disabled = true;
    let mut config = fixture.app.defaults(Tmpfs)?;
    config.disk.auto_start = false;
    fixture.app.deploy(&config, false, false)?;
    assert_eq!(fixture.app.load()?, config);
    assert!(!fixture.app.service_loaded(Tmpfs)? && fixture.app.service_disabled(Tmpfs)?);

    fixture.mac.borrow_mut().disabled = false;
    fixture.app.deploy(&config, false, false)?;
    assert!(fixture.app.service_loaded(Tmpfs)?);

    fixture.mac.borrow_mut().offline = true;
    let apfs = fixture.app.defaults(Apfs)?;
    fixture.app.deploy(&apfs, false, false)?;
    assert!(fixture.app.service_offline(Apfs)?);
    assert!(!fixture.app.service_loaded(Apfs)?);
    assert!(fixture.mac.borrow().loaded.is_empty());
    assert_eq!(fixture.app.load()?, apfs);
    assert!(!exists(&fixture.app.service_path(Tmpfs))?);
    Ok(())
}

#[test]
fn gui_logout_during_deployment_defers_registration() -> Result<()> {
    for logout in [
        Logout::AfterBootout,
        Logout::DuringBootout,
        Logout::DuringBootstrap,
    ] {
        let fixture = Fixture::ready();
        let mut apfs = fixture.app.defaults(Apfs)?;
        fixture.set(&apfs);
        atomic(&fixture.app.binary(), b"installed", 0o755)?;
        fixture.mac.borrow_mut().logout = Some(logout);
        apfs.disk.directories.push("引用 目录".into());
        fixture.app.deploy(&apfs, false, false)?;
        assert_eq!(fixture.app.load()?, apfs);
        assert!(fixture.app.service_offline(Apfs)?);
        assert!(fixture.mac.borrow().loaded.is_empty());
    }
    Ok(())
}

#[test]
fn failed_switch_restores_program_and_service_without_running_old_service() -> Result<()> {
    let mut fixture = Fixture::ready();
    let config = fixture.app.load()?;
    let old_file = fixture.app.service_path(Tmpfs);
    let old_definition = fs::read(&old_file)?;
    atomic(&fixture.app.binary(), b"old", 0o755)?;
    fixture.mac.borrow_mut().fail_gui = true;
    watch_launchctl(&mut fixture, |args| {
        if let ["bootstrap", _, path] = args {
            let definition = plist::Value::from_file(path)?;
            assert_eq!(
                definition.as_dictionary().unwrap()["RunAtLoad"].as_boolean(),
                Some(false)
            );
        }
        Ok(())
    });
    let next = fixture.app.defaults(Apfs)?;
    assert!(fixture.app.deploy(&next, true, false).is_err());
    assert_eq!(fs::read(fixture.app.binary())?, b"old");
    assert_eq!(fs::read(old_file)?, old_definition);
    assert_eq!(fixture.app.load()?, config);
    assert!(fixture.app.service_loaded(Tmpfs)?);
    assert!(!exists(&fixture.app.service_path(Apfs))?);
    fixture.app.check_deployment()?;
    Ok(())
}

#[test]
fn incomplete_rollback_leaves_a_record_and_blocks_overwriting() -> Result<()> {
    let mut fixture = Fixture::ready();
    let original = fs::read(fixture.app.service_path(Tmpfs))?;
    atomic(&fixture.app.binary(), b"old program", 0o755)?;
    fixture.mac.borrow_mut().fail_gui = true;
    watch_launchctl(&mut fixture, |args| {
        if let ["bootstrap", "system", _] = args {
            bail!("模拟回滚注册失败");
        }
        Ok(())
    });
    let config = fixture.app.defaults(Apfs)?;
    assert!(fixture.app.deploy(&config, true, false).is_err());

    let path = format!("{}/deployment.plist", fixture.app.base);
    let record = plist::Value::from_file(&path)?;
    let record = record.as_dictionary().unwrap();
    assert_eq!(
        record["PreviousProgram"].as_data(),
        Some(b"old program".as_slice())
    );
    assert_eq!(
        record["tmpfs"].as_dictionary().unwrap()["Definition"].as_data(),
        Some(original.as_slice())
    );
    assert!(fixture.app.check_deployment().is_err());
    assert!(fixture.app.preflight_deploy(&config, false).is_err());
    assert!(fixture.app.preflight_uninstall().is_err());
    assert_eq!(fs::read(fixture.app.service_path(Tmpfs))?, original);
    Ok(())
}

#[test]
fn missing_definition_of_loaded_service_is_recreated_without_reloading() -> Result<()> {
    let mut fixture = Fixture::ready();
    let config = fixture.app.load()?;
    atomic(&fixture.app.binary(), b"installed", 0o755)?;
    fs::remove_file(fixture.app.service_path(Tmpfs))?;
    watch_launchctl(&mut fixture, |args| {
        assert!(matches!(args, ["print", _]));
        Ok(())
    });

    fixture.app.deploy(&config, false, false)?;
    assert_eq!(fixture.app.load()?, config);
    assert!(fixture.app.service_loaded(Tmpfs)?);
    Ok(())
}

#[test]
fn rollback_preserves_a_service_file_replaced_during_bootout() -> Result<()> {
    let mut fixture = Fixture::ready();
    atomic(&fixture.app.binary(), b"installed", 0o755)?;
    let path = fixture.app.service_path(Tmpfs);
    let edited = path.clone();
    watch_launchctl(&mut fixture, move |args| {
        if let ["bootout", _] = args {
            atomic(&edited, b"new owner file", 0o644)?;
        }
        Ok(())
    });

    let config = fixture.app.defaults(Apfs)?;
    assert!(fixture.app.deploy(&config, false, false).is_err());
    assert_eq!(fs::read(&path)?, b"new owner file");
    assert!(!exists(&fixture.app.service_path(Apfs))?);
    assert!(fixture.app.check_deployment().is_err());
    Ok(())
}

#[test]
fn unknown_service_future_schema_and_unsafe_ownership_are_preserved() -> Result<()> {
    let fixture = Fixture::new();
    own(&fixture)?;
    let config = fixture.app.defaults(Tmpfs)?;
    let path = fixture.app.service_path(Tmpfs);
    fs::write(&path, b"unknown service")?;
    assert!(fixture.app.deploy(&config, true, true).is_err());
    assert_eq!(fs::read(&path)?, b"unknown service");

    let mut definition = plist::Value::from_file(&path)
        .unwrap_or_else(|_| plist::from_bytes(&fixture.app.service_xml(&config).unwrap()).unwrap());
    let plist::Value::Array(args) = definition
        .as_dictionary_mut()
        .unwrap()
        .get_mut("ProgramArguments")
        .unwrap()
    else {
        unreachable!()
    };
    args[3] = "100".into();
    plist::to_file_xml(&path, &definition)?;
    let future = fs::read(&path)?;
    assert!(fixture.app.preflight_deploy(&config, false).is_err());
    assert!(fixture.app.preflight_uninstall().is_err());
    assert_eq!(fs::read(&path)?, future);

    fs::remove_file(&path)?;
    atomic(
        &format!("{}/owner.uid", fixture.app.base),
        uid().wrapping_add(1).to_string().as_bytes(),
        0o644,
    )?;
    assert!(fixture.app.deploy(&config, true, true).is_err());
    assert!(!exists(&fixture.app.binary())?);
    Ok(())
}

#[test]
fn unmanaged_loaded_service_and_query_failure_block_installation_changes() -> Result<()> {
    let mut fixture = Fixture::ready();
    let config = fixture.app.defaults(Apfs)?;
    let old = fs::read(fixture.app.service_path(Tmpfs))?;
    fixture.mac.borrow_mut().fail_gui_query = true;
    assert!(fixture.app.preflight_deploy(&config, false).is_err());
    assert!(fixture.app.preflight_uninstall().is_err());
    fixture.mac.borrow_mut().fail_gui_query = false;

    let previous = std::mem::replace(&mut fixture.app.mock, Box::new(|_, _, _| unreachable!()));
    fixture.app.mock = Box::new(move |run_as, command, args| {
        if command == "/bin/launchctl"
            && matches!(args, ["print", key] if key.starts_with("system/"))
        {
            return Ok(b"path = /other.plist\nprogram = /other\n".to_vec());
        }
        previous(run_as, command, args)
    });
    assert!(fixture.app.preflight_deploy(&config, false).is_err());
    assert!(fixture.app.preflight_uninstall().is_err());
    assert_eq!(fs::read(fixture.app.service_path(Tmpfs))?, old);
    assert!(!exists(&fixture.app.binary())?);
    Ok(())
}

#[test]
fn uninstall_rejects_unknown_files_and_cleans_managed_paths() -> Result<()> {
    let fixture = Fixture::ready();
    atomic(&fixture.app.binary(), b"installed", 0o755)?;
    let extra = format!("{}/user/keep", fixture.app.base);
    fs::write(&extra, "保留")?;
    let path = fixture.app.service_path(Tmpfs);
    let log = format!("{}/Logs/com.saberwang8023.ramdisk.log", fixture.app.library);
    fs::write(&log, "服务日志")?;
    fs::write(format!("{log}.1"), "旧日志")?;
    fs::write(fixture.app.state_path(Tmpfs), "状态")?;
    assert!(fixture.app.remove_installation().is_err());
    assert!(fixture.app.service_loaded(Tmpfs)?);
    assert!(exists(&path)? && exists(&fixture.app.binary())?);
    assert_eq!(fs::read_to_string(&extra)?, "保留");

    fs::remove_file(extra)?;
    fixture.app.remove_installation()?;
    assert!(!exists(&fixture.app.base)? && !exists(&path)?);
    assert!(!exists(&log)? && !exists(&format!("{log}.1"))?);
    assert!(!fixture.app.service_loaded(Tmpfs)?);
    Ok(())
}

#[test]
fn service_log_rotation_reuses_the_active_file_and_keeps_one_archive() -> Result<()> {
    let fixture = Fixture::ready();
    let path = format!("{}/Logs/com.saberwang8023.ramdisk.log", fixture.app.library);
    let archive = format!("{path}.1");
    let mut active = OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(&path)?;
    let large = vec![b'x'; 1024 * 1024 + 1];
    active.write_all(&large)?;
    fixture.app.rotate_log(Tmpfs)?;
    assert_eq!(fs::read(&archive)?, large);
    assert_eq!(fs::metadata(&path)?.len(), 0);
    active.write_all(b"active output")?;
    assert_eq!(fs::read(&path)?, b"active output");
    fixture.app.rotate_log(Tmpfs)?;
    assert_eq!(fs::read(&archive)?, large);

    let next = vec![b'y'; 1024 * 1024 + 1];
    active.write_all(&next)?;
    fixture.app.rotate_log(Tmpfs)?;
    assert_eq!(
        fs::read(archive)?,
        [b"active output".as_slice(), &next].concat()
    );
    assert_eq!(fs::metadata(&path)?.len(), 0);
    Ok(())
}
