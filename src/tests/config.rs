use super::fixture::Fixture;
use crate::{
    config::FutureSchema,
    disk::DiskKind::{Apfs, Tmpfs},
};
use anyhow::Result;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

#[test]
fn default_backend_size_and_capacity_boundaries() -> Result<()> {
    let mut f = Fixture::new();
    for (mem, mib) in [(16, 512), (17, 1024), (48, 1024), (49, 2048)] {
        f.mac.borrow_mut().mem = mem;
        for kind in [Tmpfs, Apfs] {
            let cfg = f.app.defaults(kind)?;
            assert_eq!(cfg.disk.mib, mib);
            assert!(cfg.disk.auto_start && cfg.disk.exclude_from_spotlight);
            assert_eq!(cfg.level.name(), "warn");
            assert!(cfg.disk.directories.is_empty());
            assert!(cfg.disk.path.ends_with("/Ramdisk"));
        }
    }
    f.app.tmpfs = false;
    assert!(f.app.defaults(Tmpfs).is_err());
    let mut config = f.app.defaults(Apfs)?;
    f.mac.borrow_mut().mem = 16;
    for (size, ok) in [
        ("9M", true),
        ("8m", false),
        ("8g", true),
        ("8193m", false),
        ("08G", false),
        ("1.5G", false),
        ("1T", false),
        ("0m", false),
        ("18446744073709551616G", false),
    ] {
        config.disk.size = size.into();
        assert_eq!(f.app.validate(&mut config).is_ok(), ok, "{size}");
    }
    Ok(())
}

#[test]
fn strict_paths_and_directory_rules() -> Result<()> {
    let f = Fixture::new();
    for (kind, paths) in [
        (Tmpfs, vec!["~", "~/", "~/../tmp", "/Users/test", "~//etc"]),
        (Apfs, vec!["", "/", "-force", ".", "..", "a/b", "a:b"]),
    ] {
        for path in paths {
            let mut cfg = f.app.defaults(kind)?;
            cfg.disk.path = if kind == Tmpfs {
                path.into()
            } else {
                format!("{}/{path}", f.app.volumes)
            };
            assert!(f.app.validate(&mut cfg).is_err(), "{path}");
        }
    }
    let mut cfg = f.app.defaults(Tmpfs)?;
    cfg.disk.path = "~/缓存 盘".into();
    f.app.validate(&mut cfg)?;
    assert_eq!(cfg.disk.path, format!("{}/缓存 盘", f.app.home));
    for path in [
        "/", "../a", "a//b", "a/", "x:y", "   ", "~", "a/../b", "a\nb",
    ] {
        cfg.disk.directories = vec![path.into()];
        assert!(f.app.validate(&mut cfg).is_err(), "{path}");
    }
    cfg.disk.directories = vec!["目录".into(), "目录".into()];
    assert!(f.app.validate(&mut cfg).is_err());
    Ok(())
}

#[test]
fn service_roundtrip_refuses_schema_conflicts_and_mismatched_executor() -> Result<()> {
    let f = Fixture::ready();
    for kind in [Tmpfs, Apfs] {
        let mut c = f.app.defaults(kind)?;
        c.disk.auto_start = false;
        c.disk.directories = vec!["中文/空 格,逗号".into(), "--type".into(), "a & b".into()];
        f.set(&c);
        assert_eq!(f.app.load()?, c);
        let mut d: plist::Dictionary = plist::from_bytes(&f.app.service_xml(&c)?)?;
        let args = d
            .get_mut("ProgramArguments")
            .unwrap()
            .as_array_mut()
            .unwrap();
        args[3] = "2".into();
        let mut bytes = vec![];
        plist::to_writer_xml(&mut bytes, &d)?;
        assert!(
            f.app
                .parse_service(kind, &bytes)
                .unwrap_err()
                .is::<FutureSchema>()
        );
        let args = d
            .get_mut("ProgramArguments")
            .unwrap()
            .as_array_mut()
            .unwrap();
        args[3] = "1".into();
        args[0] = "/usr/bin/false".into();
        bytes.clear();
        plist::to_writer_xml(&mut bytes, &d)?;
        assert!(f.app.parse_service(kind, &bytes).is_err());
    }
    let mut args = f.app.defaults(Tmpfs)?.arguments();
    args.extend(["--size".into(), "3G".into()]);
    assert!(
        f.app
            .parse_arguments(&args.iter().map(String::as_str).collect::<Vec<_>>(), true)
            .is_err()
    );
    Ok(())
}

#[test]
fn unsafe_or_ambiguous_service_files_block_reads() -> Result<()> {
    let f = Fixture::ready();
    let path = f.app.service_path(Tmpfs);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666))?;
    assert!(f.app.load().is_err());
    fs::remove_file(&path)?;
    symlink(&f.app.home, &path)?;
    assert!(f.app.load().is_err());
    fs::remove_file(path)?;
    f.set(&f.app.defaults(Apfs)?);
    fs::write(
        f.app.service_path(Tmpfs),
        f.app.service_xml(&f.app.defaults(Tmpfs)?)?,
    )?;
    assert!(f.app.raw_service().is_err());
    Ok(())
}
