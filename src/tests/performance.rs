use super::fixture::Fixture;
use anyhow::Result;
use std::{hint::black_box, time::Instant};

// 在临时目录中使用真实文件系统。挂载、提权、索引和服务操作由测试替身处理。
#[test]
#[ignore = "手动运行发布构建的性能对比"]
fn isolated_timings() -> Result<()> {
    for action in [
        "setup",
        "setup-again",
        "_auto tmpfs",
        "_auto apfs",
        "start",
        "validate",
    ] {
        let mut samples = Vec::new();
        for _ in 0..31 {
            let setup = action.starts_with("setup");
            let mut fixture = if setup {
                Fixture::new()
            } else {
                Fixture::ready()
            };
            if action == "setup-again" {
                fixture.app.install()?;
            } else if !setup {
                fixture.set(&fixture.app.template());
                if action == "_auto apfs" {
                    fixture.set("[tmpfs]\nenabled=false\n[apfs]\nenabled=true");
                    fixture.app.admin = false;
                } else if action == "start" {
                    fixture.run("start")?;
                }
            }
            let start = Instant::now();
            match action {
                "setup" | "setup-again" => fixture.app.install()?,
                "validate" => {
                    black_box(fixture.app.validate(&fixture.app.raw()?)?);
                }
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

// 模拟服务在 setup 释放独占锁前启动。单独测量释放后等到接手的时间。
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
