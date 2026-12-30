# ramdisk-for-mac

在 macOS 12 及以上系统上，用一条命令配置一个 tmpfs 或 APFS 内存盘。支持 Apple Silicon 和 Intel。首次安装后，程序通过 launchd 在开机或登录时按需创建内存盘，完成后退出。配置保存在所选服务的 plist 中，无需编辑配置文件。

**只把可以丢弃的数据放进内存盘。** 停盘、重建、切换后端、卸载或重启电脑都可能永久清空盘内数据。程序只预建空目录，应用缓存和软链接由用户自行管理。

> v2 不自动迁移 v1。已有 v1 安装的用户请先阅读[旧版清理说明](README.zh-CN.md#从-v1-升级)。v2 发布前，Homebrew 可能仍提供旧版，请先用 `ramdisk --version` 确认版本。

## 安装和升级

每台 Mac 由一个本地账户管理。使用该账户运行命令，程序在需要时请求管理员授权。只安装可信来源的程序。

```sh
brew install saberwang8023/tap/ramdisk
ramdisk --version
ramdisk init
ramdisk status
```

首次运行 `init` 时，用方向键选择文件系统和容量，输入挂载目录或卷名。按回车接受默认值，跳过高级设置后确认创建。提交前按 Ctrl+C 取消。

| 选择 | 默认位置 | 自动启动 | 手动启停 |
|---|---|---|---|
| tmpfs | `~/Ramdisk` | 开机时 | 按需提权 |
| APFS | `/Volumes/Ramdisk` | 图形登录时 | 普通用户 |

支持 tmpfs 时优先使用它，否则向导直接使用 APFS。默认开启自动启动和 Spotlight 索引排除，不预建目录，服务日志级别为 `warn`。关闭自动启动仍会在首次初始化后创建内存盘。

后续 **v2 升级**需要两步。

```sh
brew upgrade ramdisk
ramdisk init
```

Homebrew 更新命令行程序。版本变化后，第一次 `init` 只更新受保护的系统副本，保留设置和当前挂载状态。再次运行才会进入编辑菜单。版本不一致时仍可查看状态、安全停盘或卸载。拒绝用较旧的命令自动降级。

直接下载、校验及排障方法见[安装与维护指南](README.zh-CN.md)。

## 常用命令

| 命令 | 行为 |
|---|---|
| `ramdisk init` | 首次引导创建，或编辑、修复、升级已有安装 |
| `ramdisk start` | 启动已停止的盘，保留现有盘，补做中断的初始化 |
| `ramdisk stop` | 清空并卸载运行盘，保留自启动偏好 |
| `ramdisk restart` | 按已保存的配置重新创建，清空原盘数据 |
| `ramdisk status` | 只读检查实际挂载、容量、待应用设置、服务和版本 |
| `ramdisk uninstall` | 安全停盘并删除程序部署、配置、日志及运行记录 |
| `ramdisk --help`、`ramdisk --version` | 查看帮助或版本，无需初始化 |

修改容量、挂载目录或卷名时，可以保留运行盘，等到下次创建时应用。立即重建须输入小写 `yes`。切换后端只能立即执行，已停止的盘仍保持停止。移除预建目录不会删除盘内已有文件。修改 Spotlight 偏好在下次建盘时生效。

容量支持 `auto` 或正整数加 `M`、`G`。物理内存不超过 16 GiB 时自动选择 512 MiB，超过 16 至 48 GiB 时选择 1 GiB，更大时选择 2 GiB。上限为物理内存的 50%。tmpfs 的容量指上限，APFS 至少需要 9 MiB，并会占用一部分空间存放分区表和文件系统。

## 脚本调用

```sh
# 需要管理员权限时，可先在交互终端取得授权
sudo -v
ramdisk init --non-interactive --type tmpfs --size 2G \
  --mount-point ~/Ramdisk --directory Downloads --directory 'Cache/浏览器'

# 只修改自动启动及容量。运行中的盘保持原样
ramdisk init --non-interactive --auto-start off --size 4G
ramdisk status
```

所有初始化参数见 `ramdisk init --help`。已安装时，未指定的设置保持原值。重复 `--directory` 会整体替换原列表，`--clear-directories` 清空列表。升级与配置修改须分两次执行。

`--non-interactive` 禁止配置问答和等待管理员密码，缺少授权时立即失败。`--yes` 表示允许丢失数据，不能跳过权限和设备身份检查。通过 `init` 立即重建运行盘须同时传入 `--apply --yes`。退出码为 0（成功）、1（执行或健康检查失败）、2（参数错误）、130（Ctrl+C）。

## 卸载

先备份需要保留的数据。设备忙碌或无法确认身份时，程序会停止卸载。

```sh
ramdisk uninstall
brew uninstall ramdisk
```

直接下载的用户自行删除下载的命令文件。单独执行 `brew uninstall` 会留下系统副本和服务，详见[恢复入口](README.zh-CN.md#清理与恢复)。

## 开发

在 macOS 上安装 Rust 稳定版和 Xcode 命令行工具后运行以下检查。默认测试在临时目录模拟磁盘和服务操作。

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

用 `rustup target add aarch64-apple-darwin x86_64-apple-darwin` 安装双架构目标，再执行 `cargo xtask package v2.0.0` 生成发布包、校验文件和 Homebrew 配方。

[技术设计与验收清单](docs/v2-design.md) · [版本说明](docs/releases/v2.0.0.md) · [MIT 许可证](LICENSE)
