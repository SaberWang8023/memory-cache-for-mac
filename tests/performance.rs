use anyhow::{Result, ensure};
use std::{
    env,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn measure(binary: &str, args: &[&str], count: usize) -> Result<Duration> {
    let mut command = Command::new(binary);
    command
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let start = Instant::now();
    let mut children = Vec::with_capacity(count);
    for _ in 0..count {
        children.push(command.spawn()?);
    }
    let mut success = true;
    for mut child in children {
        success &= child.wait()?.success();
    }
    ensure!(success, "{binary} {args:?} 执行失败，请检查本机安装和配置");
    Ok(start.elapsed())
}

// 只执行只读命令，包括从创建进程到退出的全部时间。并发项计整批完成时间。
#[test]
#[ignore = "需要已安装的 ramdisk 和 RAMDISK_BASELINE 指定的旧版程序"]
fn cli_timings() -> Result<()> {
    let baseline = env::var("RAMDISK_BASELINE")?;
    let binaries = [baseline.as_str(), env!("CARGO_BIN_EXE_ramdisk")];
    for (args, count) in [
        ("--version", 1),
        ("--help", 1),
        ("validate", 1),
        ("status", 1),
        ("status tmpfs", 1),
        ("status apfs", 1),
        ("status", 2),
        ("status", 8),
        ("status", 16),
    ] {
        let options: Vec<_> = args.split_whitespace().collect();
        let mut samples = [Vec::new(), Vec::new()];
        let rounds = if count == 1 { 101 } else { 15 };
        for i in 0..=rounds {
            for j in [i % 2, 1 - i % 2] {
                let elapsed = measure(binaries[j], &options, count)?;
                if i > 0 {
                    samples[j].push(elapsed);
                }
            }
        }
        let [before, after] = samples.map(|mut times| {
            times.sort_unstable();
            times[rounds / 2]
        });
        eprintln!(
            "{args} × {count} 中位数 {before:?} → {after:?}，{:.2} 倍",
            before.as_secs_f64() / after.as_secs_f64()
        );
    }
    Ok(())
}
