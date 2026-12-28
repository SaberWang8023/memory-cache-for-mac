mod config;
mod fixture;
mod lifecycle;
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
