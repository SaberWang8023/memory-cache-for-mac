use super::fixture::Fixture;
use crate::{
    config::digest,
    disk::DiskKind::{Apfs, Tmpfs},
};
use anyhow::Result;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

#[test]
fn defaults_and_capacity() -> Result<()> {
    let mut fixture = Fixture::new();
    for (mem, mib) in [(16, 512), (17, 1024), (48, 1024), (49, 2048)] {
        fixture.mac.borrow_mut().mem = mem;
        let config = fixture.app.validate(b"")?;
        assert_eq!(config.disk(Tmpfs).mib, mib);
        assert!(config.disk(Tmpfs).enabled && !config.disk(Apfs).enabled);
    }
    fixture.app.tmpfs = false;
    let config = fixture.app.validate(b"")?;
    assert!(config.disk(Apfs).enabled && !config.disk(Tmpfs).enabled);
    assert!(fixture.app.validate(b"[tmpfs]\nenabled=true").is_err());
    fixture.app.tmpfs = true;
    fixture.mac.borrow_mut().mem = 16;
    fixture
        .app
        .validate(b"[tmpfs]\nsize='4G'\n[apfs]\nenabled=true\nsize='4096m'")?;
    assert!(
        fixture
            .app
            .validate(b"[tmpfs]\nsize='4G'\n[apfs]\nenabled=true\nsize='4097m'")
            .is_err()
    );
    Ok(())
}

#[test]
fn strict_toml_and_paths() {
    let fixture = Fixture::new();
    for bad in [
        "{",
        "bad=true",
        "log_level='trace'",
        "[apfs]\nenabled=1",
        "[tmpfs]\nauto_start='true'",
        "[tmpfs]\nsize='1g'\nsize='1g'",
        "[apfs]\nmount_point='~/tmp'",
        "[tmpfs]\nvolume_name='bad'",
        "[apfs]\ndirectories=[1]",
        "[tmpfs]\npath='/'",
    ] {
        assert!(fixture.app.validate(bad.as_bytes()).is_err(), "{bad}");
    }
    for (key, values) in [
        (
            "tmpfs.size",
            vec!["0m", "08G", "1.5G", "1T", "1", "18446744073709551616G"],
        ),
        (
            "apfs.volume_name",
            vec!["/", "-force", ".", "..", "a/b", "a:b", ""],
        ),
        (
            "tmpfs.mount_point",
            vec!["~", "~/", "~/../tmp", "/Users/test", "~//etc"],
        ),
    ] {
        for value in values {
            let bad = format!("{key}='{value}'");
            assert!(fixture.app.validate(bad.as_bytes()).is_err(), "{bad}");
        }
    }
    for path in ["/", "../a", "a//b", "a/", "x:y", "   ", "~", "a/../b"] {
        assert!(
            fixture
                .app
                .validate(format!("apfs.directories=['{path}']").as_bytes())
                .is_err()
        );
    }
}

#[test]
fn configuration_preserves_comments_backups_and_conflicts() -> Result<()> {
    let fixture = Fixture::ready();
    let path = fixture.app.config_path();
    let text = b"# test\nlog_level = 'warn'\n";
    fixture.app.save(&digest(b""), text)?;
    assert_eq!(fixture.app.raw()?, text);
    assert!(fixture.app.save(&digest(b""), b"").is_err());
    assert!(fixture.app.save(&digest(text), b"broken").is_err());
    fixture.app.save(&digest(text), b"")?;
    fixture.set("invalid");
    fixture.app.save(&digest(b"invalid"), b"")?;
    assert_eq!(fs::read(format!("{path}.bak"))?, text);
    assert_eq!(fs::read(format!("{path}.invalid"))?, b"invalid");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666))?;
    assert!(fixture.app.raw().is_err());
    fs::remove_file(&path)?;
    symlink(format!("{path}.bak"), &path)?;
    assert!(fixture.app.raw().is_err());
    Ok(())
}
