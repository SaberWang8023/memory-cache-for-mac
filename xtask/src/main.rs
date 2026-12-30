use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{env, fs, path::Path, process::Command};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const TARGETS: [&str; 2] = ["aarch64-apple-darwin", "x86_64-apple-darwin"];
const PROJECT: &str = "https://github.com/SaberWang8023/ramdisk-for-mac";

fn run(cmd: &mut Command) -> Result<()> {
    ensure!(
        cmd.status()
            .with_context(|| format!("Could not launch {cmd:?}"))?
            .success(),
        "Command failed: {cmd:?}"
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
  desc "Manage a tmpfs or APFS RAM disk on macOS"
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
      安装或升级 v2 后，请运行 ramdisk init。升级后的首次执行只更新系统副本。
      从 v1 升级时请先备份盘内数据，再用 v1 程序执行 stop 和 uninstall --purge。
      执行 brew uninstall ramdisk 前，请先备份数据并运行 ramdisk uninstall。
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
        "The release tag must match the version in Cargo.toml. Expected v{VERSION}."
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
    println!(
        "Packaged {tag} for both architectures. See dist/ for the archives, checksums, and Homebrew formula."
    );
    Ok(())
}

fn main() -> Result<()> {
    env::set_current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())?;
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [cmd] if cmd == "package" => package(&format!("v{VERSION}")),
        [cmd, tag] if cmd == "package" => package(tag),
        _ => bail!("Usage: cargo xtask package [v{VERSION}]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn urls_and_digests_match_architectures() {
        let hashes = ["a".repeat(64), "b".repeat(64)];
        let text = formula(&hashes);
        assert!(text.contains("ramdisk init"));
        assert!(!text.contains("ramdisk setup"));
        assert!(text.contains("ramdisk uninstall"));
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
