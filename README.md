# ramdisk-for-mac

**English** | [简体中文](README.zh-CN.md)

Manage tmpfs and APFS RAM disks on macOS 12 or later with a single executable. Prebuilt binaries are available for Apple silicon and Intel Macs. The tool uses the disk utilities and `launchd` that ship with macOS. You don't need to install Rust or keep a background process running.

**Use RAM disks only for data you can afford to lose.** You can permanently lose files when you stop, recreate, or eject a RAM disk or restart your Mac. The tool creates empty directories only. It does not move caches, create symbolic links to them, or change application settings.

## Installation

Choose one local account to manage the RAM disks on your Mac. Run the commands below from that account. The tool calls `sudo` when it needs administrator privileges. The first time you run `ramdisk setup`, it creates the configuration file, registers the services, and tries to start disks configured for automatic startup.

**This branch is designed for a fresh installation.** It ignores legacy JSON configuration files and leaves existing services, mounts, and state files from older versions alone. Back up any files you need. If an older installation uses the same paths, follow that version's uninstall instructions to resolve the conflict. For example, if the old version has a disk mounted at `~/tmpfs`, the new version will leave it mounted. Choose a different mount point to run both versions side by side.

### Homebrew

Install from the [Homebrew tap](https://github.com/SaberWang8023/homebrew-tap). Homebrew selects the binary for your Mac's architecture.

```sh
brew install saberwang8023/tap/ramdisk
ramdisk setup
ramdisk status
```

Homebrew installs the command-line tool. The system services run a separate, root-owned copy that `ramdisk setup` installs. To upgrade both copies, run these commands in order.

```sh
brew upgrade ramdisk
ramdisk setup
```

Running `setup` again re-registers the services while preserving the Rust version's configuration and keeping running disks mounted. If the versions differ, the CLI prompts you to update the system copy. If registration fails, `setup` tries to restore the previous executable and service definitions and reload any services that were running.

If the existing configuration is invalid, `setup` installs the system copy but skips loading the services. Run `ramdisk config` to correct the configuration or `ramdisk config --reset` to back it up and restore the defaults. Then run `ramdisk setup` again to load the services. Setup stops if the configuration file has unsafe ownership or permissions.

### Direct download

Download the archive for your Mac and the matching `SHA256SUMS` file from the same [GitHub release](https://github.com/SaberWang8023/ramdisk-for-mac/releases). Choose `aarch64` for Apple silicon or `x86_64` for Intel. Place both files in an empty directory and run the following commands there. Replace the Apple silicon archive name in the example with the name of your download.

```sh
archive=ramdisk-v1.0.3-aarch64-apple-darwin.tar.gz
grep -F "  $archive" SHA256SUMS | shasum -a 256 -c - &&
  tar -xzf "$archive" &&
  codesign --verify --strict ./ramdisk &&
  ./ramdisk --version
```

Once the checks pass and you trust the source, move `ramdisk` to a directory on your `PATH` and run `ramdisk setup`. Alternatively, leave the executable where it is and use `./ramdisk` throughout this guide, starting with `./ramdisk setup`. To upgrade manually, replace the executable and run `setup` again.

Release binaries use ad hoc signatures. They have no Developer ID signature or Apple notarization. The SHA-256 checksum verifies file integrity but cannot establish the publisher's identity. Downloads through a browser may trigger [macOS security checks](https://support.apple.com/en-us/102445).

## Commands

| Command | What it does |
| --- | --- |
| `ramdisk --help`, `ramdisk --version` | Show help or the version. Both work before setup. |
| `ramdisk setup` | Install or update the protected system copy and both services. |
| `ramdisk config` | Edit a temporary copy of the configuration as a regular user with `$EDITOR` (default: `nano`). |
| `ramdisk config --reset` | Ask for confirmation, back up the configuration, and restore the defaults. |
| `ramdisk validate` | Check the configuration, disk sizes, and paths. |
| `ramdisk status` | Compare current mounts with the configuration and flag incomplete initialization. |
| `ramdisk start` | Create enabled disks, keep existing mounts, and retry incomplete initialization. |
| `ramdisk stop` | Stop managed disks and keep their automatic startup settings. |
| `ramdisk restart` | Recreate enabled disks and unmount disabled disks. |
| `ramdisk uninstall` | Remove the system copy, services, logs, and disk state files. Keep the configuration, backups, and installation owner record. |
| `ramdisk uninstall --purge` | Also remove the configuration, backups, and owner record. If the installation directory contains unknown files, report them and skip the purge. |

To manage one disk, append `tmpfs` or `apfs` to `start`, `stop`, `restart`, or `status`. For example, `ramdisk restart apfs` recreates only the APFS disk.

Before stopping or recreating a running disk, type `yes` to confirm. Only `stop` and `restart` accept `--yes` to skip confirmation. The tool never forcibly ejects a busy disk. **Once a disk is unmounted, its data is lost even if creating the replacement fails.**

## Configuration

The only active configuration file is `/Library/Application Support/Ramdisk/config.toml`. The directory and file are owned by root, with permissions of `0755` and `0644`, respectively. Keep secrets out of this file. Disk state is stored separately.

Use `ramdisk config` to edit the file. Before saving, the tool validates your changes and checks for conflicting edits. It then uses administrator privileges to back up and atomically replace the file, preserving comments and formatting. The last valid configuration is saved as `config.toml.bak`. If the original file is invalid, the tool saves it as `config.toml.invalid` and keeps the previous valid backup. It splits `$EDITOR` arguments on whitespace without shell expansion.

All fields are optional. Missing fields inherit values from the [built-in template](config/config.example.toml). Each array you supply replaces the entire default array. By default, only tmpfs is enabled on systems that support it. Other systems default to APFS only. You can also enable both disks or disable both.

This example configures a 2 GiB disk on a Mac that supports tmpfs.

```toml
log_level = "info"

[tmpfs]
enabled = true
auto_start = true
size = "2G"
mount_point = "~/tmpfs"
exclude_from_spotlight = true
directories = ["Downloads", "Cache/Chrome", "Cache/Music"]

[apfs]
enabled = false
auto_start = true
size = "auto"
volume_name = "Ramdisk"
exclude_from_spotlight = true
directories = []
```

- `enabled` controls whether a disk can start. `auto_start` controls whether it starts at boot or login. Saving the configuration leaves running disks in place. To apply a new size, path, or other setting immediately, back up your files and run `ramdisk restart`.
- `size` accepts `"auto"` or a positive integer followed by `M` or `G` (case-insensitive). With `"auto"`, each disk gets 512 MiB on Macs with up to 16 GiB of physical memory, 1 GiB on Macs with more than 16 GiB and up to 48 GiB, and 2 GiB on Macs with more than 48 GiB. The combined size of enabled disks cannot exceed 50% of physical memory. When you start or recreate just one disk, the capacity check counts the other running disk at the size it was created with. For tmpfs, the size is an upper limit. APFS requires at least `"9M"`, some of which goes to the GUID partition table and file system.
- `mount_point` must be inside the installation owner's home directory. The tool expands `~` to that directory. For APFS, set `volume_name` to a single volume name. The volume mounts at `/Volumes/<volume_name>`.
- `directories` accepts paths relative to the root of the RAM disk. Names can include Chinese characters and spaces, and paths can span multiple levels. Set `directories = []` to skip directory creation. The tool rejects unsafe paths, including empty path components, `..`, and symbolic links. Before creating a disk, it also checks for existing mounts and nonempty directories.
- `exclude_from_spotlight` tells the tool to create `.metadata_never_index` and disable Spotlight indexing. It logs a warning if either step fails.
- `log_level` accepts `error`, `warn`, `info`, or `debug`.

## Automatic startup and troubleshooting

Each service runs once when `launchd` loads it, then exits. If the user has no active graphical session, APFS startup waits until the next login. You can manage APFS manually without administrator privileges. The tool requests elevated privileges as needed to create, initialize, or unmount tmpfs.

| Disk and startup time | Service definition | Log directory |
| --- | --- | --- |
| tmpfs at boot | `/Library/LaunchDaemons/com.saberwang8023.ramdisk.plist` | `/Library/Logs/` |
| APFS at login | `~/Library/LaunchAgents/com.saberwang8023.ramdisk.plist` | `~/Library/Logs/` |

Run `ramdisk validate` and `ramdisk status` first. Then check `com.saberwang8023.ramdisk.log` and `com.saberwang8023.ramdisk.err.log` in the corresponding log directory.

- **Initialization is incomplete.** Keep the original path and size, resolve the reported error, and run `ramdisk start` to finish initialization.
- **APFS disk creation was interrupted.** If `ramdisk status apfs` reports this, run `ramdisk stop apfs`. Once it succeeds, run `ramdisk start apfs`. Before cleanup, the tool checks the device identity, size, and partition state. It refuses to eject the device if it cannot verify that the device is still the original blank RAM disk image. Inspect the device or back up your data and restart your Mac.
- **The configuration is invalid.** You can still run `ramdisk stop`. Before stopping a disk, the tool verifies the boot session, mount path, and mount identity. For APFS, it also checks the volume UUID, physical device, and RAM disk image. If you ejected only the APFS volume outside the tool, the device may still be attached. Inspect the device or back up your data and restart your Mac.
- **An operation succeeds on only one disk.** The command returns a nonzero exit code and keeps the changes that succeeded. Check the status of both disks before retrying.

## Uninstallation

Back up any files you want to keep, then run these commands in order. To remove the configuration as well, replace the second command with `ramdisk uninstall --purge`.

```sh
ramdisk stop
ramdisk uninstall
brew uninstall ramdisk
```

If you downloaded the executable directly, delete it instead of running the final Homebrew command. Removing the Homebrew package alone leaves the system copy and `launchd` services installed.
