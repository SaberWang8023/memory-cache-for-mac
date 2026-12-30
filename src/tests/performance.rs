use super::fixture::Fixture;
use crate::{
    disk::DiskKind::{Apfs, Tmpfs},
    system::{atomic, uid},
};
use anyhow::Result;
use std::{fs, hint::black_box, time::Instant};

// 在临时目录中使用真实文件系统。磁盘和服务命令均走测试替身。
#[test]
#[ignore = "手动运行发布构建的性能对比"]
fn isolated_timings() -> Result<()> {
    for action in [
        "deploy",
        "deploy-update",
        "_auto tmpfs",
        "_auto apfs",
        "start",
        "status",
    ] {
        let mut samples = Vec::new();
        for _ in 0..31 {
            let mut fixture = if action == "deploy" {
                let fixture = Fixture::new();
                fs::create_dir(&fixture.app.base)?;
                atomic(
                    &format!("{}/owner.uid", fixture.app.base),
                    uid().to_string().as_bytes(),
                    0o644,
                )?;
                fixture
            } else {
                Fixture::ready()
            };
            let mut config =
                fixture
                    .app
                    .defaults(if action == "_auto apfs" { Apfs } else { Tmpfs })?;
            match action {
                "deploy" => {}
                "deploy-update" => {
                    atomic(&fixture.app.binary(), b"installed", 0o755)?;
                    config.disk.auto_start = false;
                }
                "_auto apfs" => {
                    fixture.set(&config);
                    fixture.app.admin = false;
                }
                "start" | "status" => {
                    fixture.run("start")?;
                }
                _ => {}
            }
            let start = Instant::now();
            match action {
                "deploy" => fixture.app.deploy(&config, true, true)?,
                "deploy-update" => fixture.app.deploy(&config, false, false)?,
                _ => {
                    black_box(fixture.run(action)?);
                }
            }
            samples.push(start.elapsed());
        }
        samples.sort_unstable();
        eprintln!("{action} 中位数 {:?}，P95 {:?}", samples[15], samples[29]);
    }
    Ok(())
}

// 模拟服务在部署释放独占锁前启动。单独测量释放后等到接手的时间。
#[test]
#[ignore = "手动测量锁等待"]
fn lock_handoff() -> Result<()> {
    use std::{thread, time::Duration};
    let fixture = Fixture::ready();
    let mut samples = Vec::new();
    for _ in 0..31 {
        let held = fixture.app.lock()?;
        let unlock = thread::spawn(move || {
            thread::sleep(Duration::from_millis(5));
            let released = Instant::now();
            drop(held);
            released
        });
        let _lock = fixture.app.lock()?;
        let acquired = Instant::now();
        samples.push(acquired - unlock.join().unwrap());
    }
    samples.sort_unstable();
    eprintln!("锁交接中位数 {:?}，P95 {:?}", samples[15], samples[29]);
    Ok(())
}
