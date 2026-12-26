# ramdisk-for-mac

在 macOS 上把一部分内存用作临时磁盘。编辑一份 JSON 就能调整容量、开关自动启动、指定挂载位置和要创建的目录。可同时使用 tmpfs 和 APFS。

**内存盘只适合可丢弃的数据。停止、重建、弹出或重启系统都可能让数据永久丢失。** 程序只创建空目录，不会迁移已有缓存、创建缓存软链接或修改应用设置。

## 选择实现

两版提供相同的 `ramdisk` 命令，都能管理 tmpfs 和 APFS。在 macOS 12 及以上，请用要管理内存盘的账户**任选一条**安装命令。

| 选择 | 安装命令 | 安装要求 |
| --- | --- | --- |
| Shell 版 | `sudo ./install.sh shell` | 使用 macOS 自带的 Zsh 和系统工具，无需编译 |
| Go 版，自动编译 | `sudo ./install.sh go` | 安装时需要 Go 1.26 或更新版本，不依赖第三方 Go 模块 |
| Go 版，使用已有二进制 | `sudo ./install.sh go --binary ./dist/ramdisk` | 提供适用于本机的本项目 Go 可执行文件，无需安装 Go |

`sudo ./install.sh` 首次安装默认选 Shell，重装会沿用当前实现。无参数重装 Go 版会重新编译。没有 Go 工具链时请显式指定已有二进制。安装器会以普通用户身份编译并检查程序，再以管理员身份部署。只使用自己构建或来源可信的文件。两版在日常运行和卸载时都不需要 Go。

**切换版本**时直接执行上表中另一版的安装命令，无需先卸载或重建内存盘。每台 Mac 同时只启用一种实现，两版共用配置、运行记录和服务。切换会保留已挂载的盘和其中的文件。用 `ramdisk --version` 查看当前实现。

## 快速开始

安装完成后即可查看状态和修改配置。

```sh
ramdisk --version
ramdisk status
ramdisk config
ramdisk validate
```

例如，要创建一块 2 GiB 的 tmpfs 盘，预建两个缓存目录，可以把配置文件的**全部内容**改成下面这样。

```json
{
  "tmpfs": {
    "enabled": true,
    "size": "2G",
    "directories": ["浏览器缓存", "Build Cache"]
  },
  "apfs": { "enabled": false }
}
```

保存后下次建盘自动生效。需要立即应用时，先保存盘内有用的文件，再执行以下命令。

```sh
ramdisk restart
ramdisk status
```

安装时会同时注册两个服务，由 launchd 异步启动符合条件的后端。首次安装优先启用 tmpfs，系统没有 `mount_tmpfs` 时只启用 APFS。程序不会接管其他用户的安装或外部挂载。若仍在使用早期的 `com.local.memory-cache` 服务，请先处理旧服务和同名挂载。

## 配置文件

系统配置文件为 `/Library/Application Support/Ramdisk/config.json`，由 root 持有，普通用户可读。两版共用 [config.example.json](config/config.example.json) 作为默认模板。Shell 版在安装时复制模板，Go 版在编译时嵌入模板。

推荐直接运行 `ramdisk config`，编辑器以普通用户身份打开临时副本，优先使用 `$EDITOR`，默认使用 `nano`。保存时会校验配置并通过 `sudo` 写入。配置有误时可以继续编辑，原文件保持不变。如果编辑期间其他进程已修改正式文件，保存会中止。

以下是系统支持 tmpfs 时的完整默认配置。字段可以省略，省略的字段按默认值补齐。数组会整体替换默认列表。

```json
{
  "tmpfs": {
    "enabled": true,
    "autoStart": true,
    "size": "auto",
    "mountPoint": "~/tmpfs",
    "excludeFromSpotlight": true,
    "directories": ["Downloads", "Cache/Chrome", "Cache/Music"]
  },
  "apfs": {
    "enabled": false,
    "autoStart": true,
    "size": "auto",
    "volumeName": "Ramdisk",
    "excludeFromSpotlight": true,
    "directories": ["Downloads", "Cache/Chrome", "Cache/Music"]
  },
  "logLevel": "info"
}
```

| 字段 | 含义 |
| --- | --- |
| `enabled` | 允许启动该后端。两个都可以关闭。关闭后不会立刻卸载运行中的盘。 |
| `autoStart` | 启用时，tmpfs 随系统启动，APFS 随目标用户登录启动。设为 `false` 后仍能手动启动。 |
| `size` | `auto` 或正整数加 `M`、`G`，单位不区分大小写。例 `512M`、`2g`。 |
| `directories` | 每项是一条相对于盘根目录的路径，支持中文、空格和多级目录。缺失的父目录也会创建。`[]` 表示不预建缓存目录。 |
| `tmpfs.mountPoint` | 目标用户家目录下的子目录，使用 `~/缓存盘` 或该用户家目录下的绝对路径。 |
| `apfs.volumeName` | 单个卷名，挂载到 `/Volumes/<卷名>`。 |
| `excludeFromSpotlight` | 尝试写入 `.metadata_never_index` 并关闭索引。权限不足或系统不支持时记录警告，保留内存盘。 |
| `logLevel` | 依次为 `error`、`warn`、`info`、`debug`，每一档都包含前面的级别。 |

两个后端的 `auto` 各自按物理内存计算。物理内存不超过 16 GiB 时使用 512 MiB，超过 16 GiB 且不超过 48 GiB 时使用 1 GiB，超过 48 GiB 时使用 2 GiB。**已启用的容量合计不得超过物理内存的 50%**。单独重建还会计算另一块运行中内存盘的实际创建容量。tmpfs 的容量表示上限，APFS 的容量表示设备大小，格式化后可用空间略小。

未知或重复字段、类型错误、非法容量和路径会报错。挂载点不能覆盖已有挂载或非空目录。路径中禁止 `..`、空路径段、控制字符和冒号，操作时拒绝符号链接。管理命令保存前将上一份有效配置备份到 `config.json.bak`。若原文件已经损坏，会另存为 `config.json.invalid`，保留之前的有效备份。

## 日常管理

| 命令 | 作用 |
| --- | --- |
| `ramdisk --version` | 查看当前使用 Shell 版还是 Go 版 |
| `ramdisk config` | 编辑并保存配置 |
| `ramdisk config --reset` | 确认后备份并恢复默认值，不重建盘 |
| `ramdisk validate` | 校验配置，实际挂载前会再次检查目标位置 |
| `ramdisk status` | 对照当前运行路径、创建容量和配置值 |
| `ramdisk start` | 创建已启用的盘，保留已经运行的盘 |
| `ramdisk stop` | 卸载受管理的盘，包括后来被禁用的盘 |
| `ramdisk restart` | 按新配置重建已启用的盘，卸载已禁用的盘 |

`status`、`start`、`stop`、`restart` 可追加 `tmpfs` 或 `apfs` 指定后端。例如 `ramdisk restart apfs` 只重建 APFS。涉及 tmpfs 的管理操作会按需请求 `sudo`。APFS 建盘和目录创建以目标用户身份执行。

运行中的盘在停止或重建前需要输入 `yes`。脚本可以用 `--yes` 跳过确认，例如 `ramdisk stop tmpfs --yes`。**确认只授权卸载，程序不会强制弹出忙碌的盘，也无法恢复已卸载的数据。** 重建前先校验配置。执行中某个后端失败时，保留其他成功的盘，输出错误并返回非零退出码。

运行记录与配置分开保存。改名后仍按旧路径、启动会话和挂载标识核实原盘。APFS 还会检查卷 UUID、底层设备和 RAM 映像。无法核实时拒绝卸载。若用户在程序外只卸载了 APFS 卷，底层设备可能仍然存在，请先核对设备或在保存数据后重启系统。

## 安装位置和排查

- 命令入口为 `/usr/local/bin/ramdisk`，程序、配置及状态位于 `/Library/Application Support/Ramdisk/`。
- 系统服务位于 `/Library/LaunchDaemons/com.local.ramdisk.plist`，日志位于 `/Library/Logs/memory-cache.log` 和 `/Library/Logs/memory-cache.err.log`。
- 用户服务位于 `~/Library/LaunchAgents/com.local.ramdisk.plist`，日志位于 `~/Library/Logs/memory-cache.log` 和 `~/Library/Logs/memory-cache.err.log`。
- 手动运行时消息显示在终端。自动启动未成功时，先运行 `ramdisk validate`，再查看对应服务的错误日志。

## 卸载

先保存要保留的数据。仍有受管理的盘在运行时，卸载程序会拒绝继续。

```sh
ramdisk stop
sudo ./uninstall.sh
```

默认移除命令、服务和日志，保留配置、备份及目标用户记录。要一并清除这些记录，可将最后一条命令换成 `sudo ./uninstall.sh --purge`。卸载程序不会递归删除挂载目录。

## 目录与构建

| 目录 | 内容 |
| --- | --- |
| [src/shell](src/shell/) | Shell 命令、安装器、配置与磁盘管理 |
| [src/go](src/go/) | Go 实现和单元测试 |
| [config](config/) | 两版共用的默认配置 |
| [scripts](scripts/) | 安装选择、卸载识别和 Go 构建脚本 |
| [tests](tests/) | 共用的集成测试、模拟系统命令和版本切换测试 |
| `dist/` | 本地编译产物，不纳入版本控制 |

若要单独构建 Go 版，在仓库根目录运行以下命令。项目通过 `mise.toml` 选用 Go 1.26.12，以保留 macOS 12 支持。使用其他工具链时，可用 `otool -l ./dist/ramdisk` 核对 `LC_BUILD_VERSION`。

```sh
CGO_ENABLED=0 go build -trimpath -o ./dist/ramdisk ./src/go
./dist/ramdisk --version
```

## 开发验证

在 macOS 上以普通用户执行。只验证 Shell 版时，执行第一条命令即可。

```sh
./tests/run.sh shell
./tests/run.sh go
./tests/run.sh switch
go test ./...
go vet ./...
```

`./tests/run.sh` 一次运行全部三组集成测试。测试在临时目录中调用安装和卸载入口，模拟挂载、提权、服务注册和索引操作，不修改系统服务或真实挂载。
