# Ramdisk 安装与维护指南

[返回首页](README.md) · [技术设计](docs/v2-design.md)

## 从 v1 升级

v2 每台 Mac 只管理一个内存盘。v1 的 TOML、两项服务和运行记录无法直接沿用。**先另行保存两个盘中的有用文件，记下要保留的设置。** 在仍使用 v1 的情况下依次执行以下命令。

```sh
ramdisk --version
ramdisk stop
ramdisk uninstall --purge
```

确认旧服务清理完毕后再安装 v2 并执行 `ramdisk init`。如果已经升级外部命令，先核对系统副本的版本。以下清理命令只适用于确认仍为 v1 的系统副本。

```sh
old="/Library/Application Support/Ramdisk/ramdisk"
"$old" --version
"$old" stop
"$old" uninstall --purge
```

若此前只执行过 v1 的普通卸载，系统副本可能已被删除，但配置和归属记录仍在。可用可信来源的 v1 命令执行 `uninstall --purge`。遇到未知文件或归属冲突时请先核实，切勿直接删除设备记录或强制弹出设备。

## 直接下载

从 [GitHub Releases](https://github.com/SaberWang8023/ramdisk-for-mac/releases) 获取对应架构的压缩包及同一版本的 `SHA256SUMS`。以下示例用于已发布的 Apple Silicon 版本。Intel 用户把 `aarch64` 换成 `x86_64`。在空目录中执行。

```sh
archive=ramdisk-v2.0.0-aarch64-apple-darwin.tar.gz
grep -F "  $archive" SHA256SUMS | shasum -a 256 -c - &&
  tar -xzf "$archive" &&
  codesign --verify --strict ./ramdisk &&
  ./ramdisk --version
```

压缩包采用临时签名，没有 Developer ID 签名及 Apple 公证。校验值用于核对完整性，仍需确认下载来源。确认后运行 `./ramdisk init`。可以把命令放在自己的 PATH 目录中。手动更新时用新下载的命令执行 `./ramdisk init`。

## 文件与权限

| 内容 | 位置 |
|---|---|
| 受保护的程序、安装账户归属 | `/Library/Application Support/Ramdisk/` |
| tmpfs 配置和开机服务 | `/Library/LaunchDaemons/com.saberwang8023.ramdisk.plist` |
| APFS 配置和登录服务 | `~/Library/LaunchAgents/com.saberwang8023.ramdisk.plist` |
| tmpfs 日志 | `/Library/Logs/com.saberwang8023.ramdisk.log` |
| APFS 日志 | `~/Library/Logs/com.saberwang8023.ramdisk.log` |

只有当前后端拥有服务定义。程序将配置写入启动参数及自动启动字段。请勿直接编辑 plist 或在路径中包含秘密。运行记录与服务配置分开存储，前者用来核对本次开机的设备身份。程序利用 `owner.uid` 的扩展属性记录已部署过的后端及服务文件身份，用于核实损坏文件和限定日志清理范围。

tmpfs 挂载点须在安装账户家目录下。APFS 只接受单个卷名。预建目录使用相对路径，支持多级目录、中文、空格和逗号。已有非空目录、符号链接及外来挂载不会被覆盖。

## 清理与恢复

- **查看状态**　先用 `ramdisk status` 查看已核实的运行盘、期望配置和服务状态。已停止且配置健康时也返回成功。Spotlight 的设置偏好与实测结果分开展示。
- **目录初始化失败**　排除权限、链接或路径冲突后执行 `ramdisk start`，按创建该盘时的参数补做。无需为此重建内存盘。
- **配置缺失或损坏**　用交互式 `ramdisk init` 尝试恢复。运行记录可提供当前盘的位置和固定容量。无法确认服务归属或遇到更高版本格式时，程序会拒绝覆盖。仍可在身份核验通过后用 `ramdisk stop` 停盘。若配置和运行盘均无法核实，卸载会中止。请先确认挂载状态，并通过交互式 `ramdisk init` 恢复配置。
- **设备创建中断**　执行 `ramdisk status` 核实设备。按提示运行 `ramdisk stop` 清理可识别的设备。设备号被复用、外部弹出卷但映像仍在，或无法确认身份时，先保留现场并备份数据，再考虑重启。
- **部署中断**　发现临时回滚记录时，先核对服务与系统副本，保留原记录供恢复使用。回滚记录仅管理员可读，可用 `sudo ramdisk status` 查看上一次记录的进度。程序不会自动覆盖未知状态。部署回滚无法恢复已卸载盘内的数据。
- **查看日志**　在高级设置选择 `debug` 可记录各阶段耗时。服务在本次自动启动操作结束时检查日志大小，超过 1 MiB 时轮转并保留一份 `.1` 历史。手动操作的反馈直接输出到终端。
- **已误删外部命令**　若已保存有用数据，仍可用以下 v2 系统副本入口卸载。程序只会尝试清理自行创建且身份匹配的空挂载点。

```sh
"/Library/Application Support/Ramdisk/ramdisk" uninstall
```
