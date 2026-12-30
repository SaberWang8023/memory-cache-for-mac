mod config;
pub(crate) mod fixture;
mod lifecycle;
mod performance;
mod setup;

use crate::cli::run as cli;
use anyhow::Result;
use fixture::Fixture;
use std::fs;

#[test]
fn cli_rejects_invalid_arguments() {
    for args in [
        "start --yes",
        "status x",
        "restart --yes --yes",
        "stop tmpfs apfs",
        "_auto",
        "config --yes",
        "uninstall --all",
        "setup --help-more",
    ] {
        assert!(
            cli(&args.split_whitespace().collect::<Vec<_>>()).is_err(),
            "{args}"
        );
    }
}

#[test]
fn lock_is_exclusive_and_released_on_close() -> Result<()> {
    let fixture = Fixture::ready();
    let held = fixture.app.lock()?;
    let other = fs::File::open(&fixture.app.base)?;
    assert!(matches!(
        other.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    drop(held);
    other.try_lock()?;
    Ok(())
}

#[test]
fn status_readers_share_the_lock_but_exclude_writers() -> Result<()> {
    let mut fixture = Fixture::ready();
    let reader = fixture.app.status_lock()?;
    let second = fs::File::open(&fixture.app.base)?;
    second.try_lock_shared()?;
    let writer = fs::File::open(&fixture.app.base)?;
    assert!(matches!(
        writer.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    drop(reader);
    fixture.run("status")?;
    assert!(matches!(
        writer.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    drop(second);
    writer.try_lock()?;
    Ok(())
}

#[test]
fn waiting_commands_acquire_the_lock_after_release() -> Result<()> {
    for shared in [true, false] {
        let fixture = Fixture::ready();
        let held = fixture.app.lock()?;
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(5));
            drop(held);
        });
        let acquired = if shared {
            fixture.app.status_lock()?
        } else {
            fixture.app.lock()?
        };
        release.join().unwrap();
        let probe = fs::File::open(&fixture.app.base)?;
        assert!(matches!(
            probe.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        assert_eq!(probe.try_lock_shared().is_ok(), shared);
        drop(acquired);
    }
    Ok(())
}
