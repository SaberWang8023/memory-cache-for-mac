use std::process::{Command, Output, Stdio};

fn run(args: &[&str], locale: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ramdisk"))
        .args(args)
        .env_clear()
        .env("LANG", locale)
        .env("CLICOLOR_FORCE", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn success(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    assert!(!output.stdout.contains(&0x1b));
    String::from_utf8(output.stdout).unwrap()
}

fn usage_error(output: Output) -> String {
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.contains(&0x1b));
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn prints_help_and_version_without_installation() {
    let help = success(run(&["--help"], "en_US.UTF-8"));
    assert!(help.contains("Usage:") && help.contains("Commands:"));
    for command in ["init", "start", "stop", "restart", "status", "uninstall"] {
        assert!(
            help.lines()
                .any(|line| line.split_whitespace().next() == Some(command))
        );
    }
    for removed in ["setup", "validate", "--purge", "--keep", "_auto", "_commit"] {
        assert!(!help.contains(removed));
    }
    assert_eq!(success(run(&["-h"], "ja_JP.UTF-8")), help);
    assert_eq!(success(run(&[], "C")), help);

    let version = format!("ramdisk {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(success(run(&["-V"], "zh_CN.UTF-8")), version);
    assert_eq!(success(run(&["--version"], "en_US.UTF-8")), version);
}

#[test]
fn prints_localized_subcommand_help() {
    let help = success(run(&["init", "--help"], "zh_CN.UTF-8"));
    for text in [
        "用法",
        "初始化",
        "tmpfs 或 apfs",
        "--mount-point",
        "--name",
        "--directory",
        "--log-level",
    ] {
        assert!(help.contains(text), "{help}");
    }
    assert!(!help.contains("possible values"));
    let status = success(run(&["status", "-h"], "en_US.UTF-8"));
    assert!(status.contains("ramdisk status"));
    assert!(!status.contains("--non-interactive") && !status.contains("--json"));
}

#[test]
fn rejects_removed_commands_and_options_before_management() {
    for command in ["setup", "config", "validate"] {
        let error = usage_error(run(&[command], "C"));
        assert!(error.contains("ramdisk init"));
    }
    for (args, argument) in [
        (&["stop", "tmpfs"][..], "tmpfs"),
        (&["start", "--yes"][..], "--yes"),
        (&["uninstall", "--purge"][..], "--purge"),
        (&["status", "--json"][..], "--json"),
    ] {
        let error = usage_error(run(args, "zh_CN.UTF-8"));
        assert!(error.contains("未知参数") && error.contains(argument));
    }
}

#[test]
fn init_requires_an_explicit_script_mode_without_a_terminal() {
    let error = usage_error(run(&["init"], "C"));
    assert!(error.contains("No terminal") && error.contains("ramdisk init --non-interactive"));
    let error = usage_error(run(&["init", "--size", "1G"], "C"));
    assert!(error.contains("require --non-interactive"));
}

#[test]
fn init_reports_invalid_values_and_conflicts_before_installation() {
    let cases: &[(&[&str], &[&str])] = &[
        (&["--size", "4GB"], &["--size", "正整数"]),
        (&["--type", "other"], &["--type", "tmpfs", "apfs"]),
        (
            &["--type", "tmpfs", "--name", "示例盘"],
            &["--name", "APFS"],
        ),
        (&["--auto-start", "false"], &["--auto-start", "on", "off"]),
        (
            &["--clear-directories", "--directory", "缓存"],
            &["--clear-directories", "--directory"],
        ),
        (&["--directory", "../缓存"], &["--directory", "../缓存"]),
    ];
    for (flags, expected) in cases {
        let args = ["init", "--non-interactive"]
            .into_iter()
            .chain(flags.iter().copied())
            .collect::<Vec<_>>();
        let error = usage_error(run(&args, "zh_CN.UTF-8"));
        for text in *expected {
            assert!(error.contains(text), "{error}");
        }
    }
}

#[test]
fn uninstall_requires_consent_before_looking_up_the_installation() {
    for args in [&["uninstall"][..], &["uninstall", "--non-interactive"]] {
        assert!(usage_error(run(args, "zh_CN.UTF-8")).contains("--yes"));
    }
}

#[test]
fn invalid_utf8_is_a_usage_error() {
    use std::os::unix::ffi::OsStrExt;
    let output = Command::new(env!("CARGO_BIN_EXE_ramdisk"))
        .arg(std::ffi::OsStr::from_bytes(&[0xff]))
        .output()
        .unwrap();
    assert!(usage_error(output).contains("UTF-8"));
}

#[test]
fn service_errors_are_logged_in_english_regardless_of_locale() {
    use std::os::unix::ffi::OsStrExt;
    let output = Command::new(env!("CARGO_BIN_EXE_ramdisk"))
        .env("LC_ALL", "zh_CN.UTF-8")
        .arg("_auto")
        .arg(std::ffi::OsStr::from_bytes(&[0xff]))
        .output()
        .unwrap();
    let text = usage_error(output);
    assert!(text.starts_with('[') && text.contains("] [error] Arguments must be valid UTF-8."));
}

#[test]
fn help_tolerates_early_pipe_close() {
    for args in [&[][..], &["init", "--help"], &["--version"]] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let result = Command::new(env!("CARGO_BIN_EXE_ramdisk"))
            .args(args)
            .stdout(writer)
            .output()
            .unwrap();
        assert!(
            result.status.success() && result.stderr.is_empty(),
            "{result:?}"
        );
    }
}
