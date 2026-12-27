use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{env, fs, path::Path, process::Command};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const TARGETS: [&str; 2] = ["aarch64-apple-darwin", "x86_64-apple-darwin"];
const PROJECT: &str = "https://github.com/SaberWang8023/memory-cache-for-mac";

fn run(cmd: &mut Command) -> Result<()> {
    ensure!(
        cmd.status()
            .with_context(|| format!("无法启动 {cmd:?}"))?
            .success(),
        "命令失败 {cmd:?}"
    );
    Ok(())
}

fn filename(target: &str) -> String {
    format!("ramdisk-v{VERSION}-{target}.tar.gz")
}

fn formula(hashes: &[String; 2]) -> String {
    let [arm, intel] = TARGETS.map(filename);
    let [arm_hash, intel_hash] = hashes;
    format!(
        r##"class Ramdisk < Formula
  desc "管理 macOS 的 tmpfs 和 APFS 内存盘"
  homepage "{PROJECT}"
  version "{VERSION}"
  license "MIT"

  on_macos do
    on_arm do
      url "{PROJECT}/releases/download/v{VERSION}/{arm}"
      sha256 "{arm_hash}"
    end
    on_intel do
      url "{PROJECT}/releases/download/v{VERSION}/{intel}"
      sha256 "{intel_hash}"
    end
  end

  depends_on macos: :monterey

  def install
    bin.install "ramdisk"
  end

  def caveats
    <<~EOS
      安装或升级后请执行 ramdisk setup。
      卸载前请先保存盘内数据，执行 ramdisk stop 和 ramdisk uninstall。
    EOS
  end

  test do
    assert_equal "ramdisk {VERSION}", shell_output("#{{bin}}/ramdisk --version").strip
  end
end
"##
    )
}

fn package(tag: &str) -> Result<()> {
    ensure!(
        tag == format!("v{VERSION}"),
        "标签必须与 Cargo.toml 一致，应为 v{VERSION}"
    );
    let dir = Path::new("dist");
    fs::create_dir_all(dir)?;
    let mut sums = String::new();
    let mut hashes = [String::new(), String::new()];
    for (i, target) in TARGETS.iter().enumerate() {
        run(Command::new(env!("CARGO"))
            .args([
                "build",
                "--locked",
                "--release",
                "--bin",
                "ramdisk",
                "--target",
                target,
                "--target-dir",
                "target",
            ])
            .env("MACOSX_DEPLOYMENT_TARGET", "12.0"))?;
        let tmp = tempfile::tempdir()?;
        let exe = tmp.path().join("ramdisk");
        fs::copy(format!("target/{target}/release/ramdisk"), &exe)?;
        run(Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-", "--timestamp=none"])
            .arg(&exe))?;
        run(Command::new("/usr/bin/codesign")
            .args(["--verify", "--strict"])
            .arg(&exe))?;
        if target.starts_with(env::consts::ARCH) {
            let installed = dir.join("ramdisk");
            let mut local = tempfile::NamedTempFile::new_in(dir)?;
            std::io::copy(&mut fs::File::open(&exe)?, &mut local)?;
            local
                .as_file()
                .set_permissions(fs::metadata(&exe)?.permissions())?;
            local.persist(installed)?;
        }
        let name = filename(target);
        let archive = dir.join(&name);
        run(Command::new("/usr/bin/tar")
            .env("COPYFILE_DISABLE", "1")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(tmp.path())
            .arg("ramdisk"))?;
        let hash = format!("{:x}", Sha256::digest(fs::read(archive)?));
        sums.push_str(&format!("{hash}  {name}\n"));
        hashes[i] = hash;
    }
    fs::write(dir.join("SHA256SUMS"), sums)?;
    fs::write(dir.join("ramdisk.rb"), formula(&hashes))?;
    println!("已生成 {tag} 的双架构发布包、校验文件和 Homebrew 配方，位于 dist/");
    Ok(())
}

fn main() -> Result<()> {
    env::set_current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())?;
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [cmd] if cmd == "package" => package(&format!("v{VERSION}")),
        [cmd, tag] if cmd == "package" => package(tag),
        _ => bail!("用法 cargo xtask package [v{VERSION}]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn urls_and_digests_match_architectures() {
        let hashes = ["a".repeat(64), "b".repeat(64)];
        let text = formula(&hashes);
        for (i, target) in TARGETS.iter().enumerate() {
            assert!(text.contains(&format!(
                "v{VERSION}/{}\"\n      sha256 \"{}\"",
                filename(target),
                hashes[i]
            )));
        }
    }
    #[test]
    fn reject_wrong_tag() {
        assert!(package("v0.0.0").is_err());
    }
}
