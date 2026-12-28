# ramdisk-for-mac

用一个 Rust 可执行文件管理 macOS 的 tmpfs 和 APFS 内存盘。目标系统为 macOS 12 及以上，分别提供 Apple Silicon 和 Intel 预编译包。运行时使用 macOS 自带的磁盘工具和 launchd，无需安装 Rust，也没有常驻管理进程。

**内存盘只适合可以丢弃的数据。停止、重建、弹出或重启系统都可能永久丢失盘内文件。** 程序只创建空目录，不迁移缓存、不创建缓存软链接，也不更改应用设置。

## 安装

每台 Mac 由一个本地账户管理。请使用该账户执行以下命令，需要管理员权限时程序会调用 `sudo`。首次 `setup` 会创建配置、注册服务并尝试启动启用了自启动的盘。

**本分支按全新安装设计。** 不读取旧版 JSON 配置，不迁移或接管旧服务、挂载和运行记录。先保存有用的数据。若已安装旧版，请使用对应版本的卸载流程处理路径冲突。旧版占用 `~/tmpfs` 时，新版不会卸载它。需要并存时，请在新版配置中选择另一个挂载点。

### Homebrew

通过 [Homebrew Tap](https://github.com/SaberWang8023/homebrew-tap) 安装，Homebrew 会按本机架构选择预编译包。

```sh
brew install saberwang8023/tap/ramdisk
ramdisk setup
ramdisk status
```

Homebrew 负责安装命令。系统服务只执行 `setup` 部署的、由 root 持有的副本。升级时执行以下两步。

```sh
brew upgrade ramdisk
ramdisk setup
```

重复执行 `setup` 会保留 Rust 版配置和运行中的盘，并重新注册服务。版本不一致时命令会提示更新。服务注册失败时会尝试恢复先前部署的程序、服务定义及加载状态。

如果保留的配置内容无效，`setup` 会部署系统副本并提示修复，暂不加载服务。执行 `ramdisk config` 修正配置，或用 `ramdisk config --reset` 备份并恢复默认值，再执行 `ramdisk setup` 加载服务。配置文件归属或权限不安全时，安装仍会中止。

### 直接下载

从 [GitHub Releases](https://github.com/SaberWang8023/ramdisk-for-mac/releases) 下载对应架构的压缩包和同一版本的 `SHA256SUMS`。Apple Silicon 选 `aarch64`，Intel 选 `x86_64`。以下示例在空目录中安装 Apple Silicon 版，版本号按实际下载文件调整。

```sh
archive=ramdisk-v1.0.0-aarch64-apple-darwin.tar.gz
grep -F "  $archive" SHA256SUMS | shasum -a 256 -c - &&
  tar -xzf "$archive" &&
  codesign --verify --strict ./ramdisk &&
  ./ramdisk --version
```

确认校验通过和下载来源可信后，将 `ramdisk` 放在自己的 `PATH` 目录中，或保留在原处，执行 `./ramdisk setup`。后续命令相应使用 `./ramdisk`。手动升级时替换命令文件并重新执行 `setup`。

发布包使用临时签名（ad-hoc），没有 Developer ID 签名和 Apple 公证。SHA-256 用于核对文件完整性，不能证明发布者身份。浏览器下载可能触发 [macOS 安全检查](https://support.apple.com/zh-cn/102445)。

## 常用命令

| 命令 | 行为 |
| --- | --- |
| `ramdisk --help`、`ramdisk --version` | 查看帮助或版本，无需初始化 |
| `ramdisk setup` | 初始化或更新受保护的系统副本及两项服务 |
| `ramdisk config` | 使用普通用户的 `$EDITOR` 编辑临时副本，默认 `nano` |
| `ramdisk config --reset` | 确认后备份配置并恢复默认值 |
| `ramdisk validate` | 校验配置、容量和路径 |
| `ramdisk status` | 对照实际挂载和配置，检查是否需要补做初始化 |
| `ramdisk start` | 创建已启用的盘，保留已有挂载，重试未完成的初始化 |
| `ramdisk stop` | 停止已管理的盘，保留自启动偏好 |
| `ramdisk restart` | 重建已启用的盘并卸载已禁用的盘 |
| `ramdisk uninstall` | 删除系统部署、服务、日志和运行记录，保留配置、备份和安装归属 |
| `ramdisk uninstall --purge` | 同时清理配置、备份及归属。遇到未知文件时保留并报告 |

`start`、`stop`、`restart`、`status` 后可追加 `tmpfs` 或 `apfs` 单独操作。例如 `ramdisk restart apfs` 只重建 APFS。停止或重建运行中的盘前需要输入 `yes`。只有 `stop` 和 `restart` 接受 `--yes` 跳过确认。忙碌的盘不会被强制弹出。即使重建失败，已经卸载的盘也无法找回原数据。

## 配置

唯一生效配置为 `/Library/Application Support/Ramdisk/config.toml`。目录权限为 `0755`，配置权限为 `0644`，两者由 root 持有。请勿在配置中保存秘密。运行记录与配置分开存储。

推荐使用 `ramdisk config`。保存时程序会校验内容、检查编辑冲突，再提权备份并原子替换文件，保留注释与格式。上一份有效配置保存在 `config.toml.bak`。如果原文件损坏，则保存到 `config.toml.invalid`，保留原有的有效备份。编辑器参数用空白分隔，不执行 Shell 展开。

字段均可省略，缺失字段按[内置模板](config/config.example.toml)补全，数组整体替换。支持 tmpfs 时默认只启用 tmpfs，否则只启用 APFS。也可以同时启用两种盘或全部禁用。以下示例在支持 tmpfs 的系统上配置一个 2 GiB 的盘。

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

- `enabled` 决定能否启动，`auto_start` 决定开机或登录时是否启动。保存配置不会自动卸载或重建现有盘。要立即应用新容量、路径等设置，请先备份盘内文件，再执行 `ramdisk restart`。
- `size` 支持 `"auto"` 或正整数加 `M`、`G`，单位不区分大小写。自动容量按物理内存计算，不超过 16 GiB 时每盘 512 MiB，超过 16 且不超过 48 GiB 时每盘 1 GiB，更大时每盘 2 GiB。启用容量合计不得超过物理内存的 50%。单盘操作也会计入另一盘实际创建时的容量。tmpfs 设置的是容量上限。启用 APFS 时至少需 `"9M"`，其中一部分空间用于 GPT 分区表和文件系统。
- `mount_point` 必须位于安装用户家目录下，`~` 按该账户展开。APFS 的 `volume_name` 是单个卷名，挂载在 `/Volumes/<卷名>`。
- `directories` 只接受盘内相对路径，支持中文、空格和多级目录。`[]` 表示不预建。拒绝空路径段、`..`、符号链接等不安全路径，建盘前还会检查外部挂载和非空目录。
- `exclude_from_spotlight` 会尝试创建 `.metadata_never_index` 并关闭索引，失败时记录警告。`log_level` 可选 `error`、`warn`、`info`、`debug`。

## 自动启动与排查

两个服务由 launchd 加载时各运行一次，完成后退出。APFS 在图形会话尚未上线时等到下次登录。手动操作 APFS 无需管理员权限，创建、初始化或卸载 tmpfs 时按需提权。

| 后端 | 服务定义 | 日志目录 |
| --- | --- | --- |
| tmpfs，开机启动 | `/Library/LaunchDaemons/com.saberwang8023.ramdisk.plist` | `/Library/Logs/` |
| APFS，登录启动 | `~/Library/LaunchAgents/com.saberwang8023.ramdisk.plist` | `~/Library/Logs/` |

先执行 `ramdisk validate` 和 `ramdisk status`，再查看相应目录下的 `com.saberwang8023.ramdisk.log` 和 `com.saberwang8023.ramdisk.err.log`。

- 初始化未完成时，保持创建时的路径和容量不变，排除错误后执行 `ramdisk start` 补做初始化。
- 如果 `ramdisk status apfs` 提示设备创建中断，请先执行 `ramdisk stop apfs`，成功后再执行 `ramdisk start apfs`。清理前程序会核对设备身份、容量和分区状态。若无法确认设备仍是原来的空白 RAM 映像，程序会拒绝弹出，请先核对设备或保存数据后重启。
- 配置损坏时仍可执行 `ramdisk stop`。停盘会核对启动会话、挂载路径与身份。APFS 还会核对卷 UUID、物理设备和 RAM 映像。若只在外部弹出了 APFS 卷，设备可能仍在线，请先核对设备或在保存数据后重启。
- 双盘操作部分失败时会返回非零退出码，保留已成功的操作。请查看状态后再决定是否重试。

## 卸载

先保存盘内需要保留的文件，再按顺序执行。要删除配置，请将第二步换成 `ramdisk uninstall --purge`。

```sh
ramdisk stop
ramdisk uninstall
brew uninstall ramdisk
```

直接下载的用户最后自行删除下载的命令文件即可。单独移除 Homebrew 包不会清理系统副本和 launchd 服务。

## 开发与验证

在 macOS 上安装 Xcode 命令行工具和稳定版 Rust，使用普通用户执行以下命令。测试在临时目录中模拟系统服务、提权和磁盘命令，不操作真实挂载。

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --release --locked
cargo xtask package
./dist/ramdisk --version
(cd dist && shasum -a 256 -c SHA256SUMS)
```

[打包工具](xtask/src/main.rs) 在 `dist/` 生成本机命令、两个只含 `ramdisk` 的压缩包、`SHA256SUMS` 和 `ramdisk.rb`。最低部署版本设为 macOS 12.0。交叉编译成功不能代替目标机上的实际挂载验证。首次发布前，建议在隔离的测试 Mac 上验证安装、重启登录、双盘启停、升级和卸载。

## 发布

在根目录 `Cargo.toml` 的 `[workspace.package]` 更新版本，运行 `cargo check --workspace` 同步 `Cargo.lock`。可在 `docs/releases/v<版本号>.md` 编写发布说明，缺省时由 GitHub 自动生成。提交并推送经过验证的版本修改。标签必须为 `v` 加完整版本号。

例如发布 1.0.0 时，在待发布提交上执行以下命令。

```sh
git tag v1.0.0
git push origin v1.0.0
```

[GitHub Actions 工作流](.github/workflows/ci.yml) 在两个架构上检查格式、Clippy、测试与 CLI。版本标签通过检查后，工作流会构建并校验两个发布包，将它们与校验文件、配方一起发布到 GitHub Release。

正式发布成功后，工作流会下载最新正式版的配方、校验文件和双架构压缩包，核对版本、下载地址和 SHA-256，再更新 [Tap 配方](https://github.com/SaberWang8023/homebrew-tap/blob/master/Formula/ramdisk.rb)。相同内容不会重复提交。需要补发时，从默认分支执行以下命令，仅同步最新正式版，不会重新打包或创建 Release。

```sh
gh workflow run ci.yml -R SaberWang8023/ramdisk-for-mac --ref master
```

主仓库的 Actions 变量 `HOMEBREW_TAP_ENABLED` 设为 `true` 时启用同步。Tap 仓库的可写部署密钥仅用于该仓库，私钥保存在主仓库的 Actions Secret `HOMEBREW_TAP_DEPLOY_KEY`。轮换密钥时，先将新公钥添加到 Tap 的 Deploy keys 并允许写入，再更新主仓库的 Secret。手动同步验证成功后移除旧公钥。

若升级后发现问题，可从之前的可信 Release 取回匹配架构的程序，先确认配置和运行记录兼容，再执行该版本的 `setup`。若无法确认兼容性，先用当前版本保存数据、停止内存盘并卸载，不要让旧程序直接接管挂载。
