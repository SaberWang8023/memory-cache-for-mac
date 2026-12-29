# 初始化和命令行性能

基线是 `c9040a3`，测试机为 Apple Silicon，macOS 27.3.1，Rust 1.100.0。两端均使用 `--release --locked`。下表给出一次本机测试的中位数，耗时单位为毫秒，加速倍数等于基线耗时除以分支耗时。**初始化和单次命令均未达到 100 倍。**

## 独立进程

测试机已有 1.0.1 系统副本，tmpfs 正在运行，APFS 已禁用。两份 1.0.2 程序均保留版本不一致的提示。每轮交替执行新旧程序，输出重定向到空设备。各预热一次，单进程测 101 轮，并发测 15 轮。并发项从启动第一个进程计时到最后一个进程退出。调度、磁盘活动和锁竞争会影响结果。

| 命令 | 基线 | 分支 | 倍数 |
| --- | ---: | ---: | ---: |
| `--version` | 1.660 | 1.718 | 0.97 |
| `--help` | 1.498 | 1.508 | 0.99 |
| `validate` | 2.411 | 2.358 | 1.02 |
| `status` | 2.374 | 2.337 | 1.02 |
| `status tmpfs` | 2.406 | 2.399 | 1.00 |
| `status apfs` | 2.515 | 2.526 | 1.00 |
| 2 个并发 `status` | 112.163 | 6.308 | 17.78 |
| 8 个并发 `status` | 318.766 | 7.798 | 40.88 |
| 16 个并发 `status` | 320.775 | 9.830 | 32.63 |

单次 `status` 要达到 100 倍，创建进程到退出总共只有约 24 微秒。作为量级参考，本机单独用 `posix_spawn` 和 `waitpid` 启动并等待 `/usr/bin/true` 的中位数约为 824 微秒。几乎不做工作的命令也有进程开销，百分之几的差异可能受测量波动影响。

## 隔离测试

每项测 31 轮，使用临时目录和真实文件读写。测试替身负责账户、系统查询、提权、挂载、分区、索引和服务注册。安装时复制的是测试程序。计时不含测试目录准备和进程启动。实际安装、挂载和 APFS 格式化的总耗时仍需在可重建的 Mac 上验证。

| 操作 | 基线 | 分支 | 倍数 |
| --- | ---: | ---: | ---: |
| 首次 `setup` | 28.309 | 17.068 | 1.66 |
| 重复 `setup` | 21.198 | 11.088 | 1.91 |
| `_auto tmpfs` | 16.066 | 3.951 | 4.07 |
| `_auto apfs` | 15.083 | 4.581 | 3.29 |
| 盘已运行时 `start` | 0.172 | 0.131 | 1.31 |
| 配置读取和校验 | 0.116 | 0.070 | 1.67 |

独占锁交接另行计时。让另一线程持锁约 5 毫秒，只测释放到等待方取得锁的时间，中位数从 98.54 毫秒降至 26.67 微秒。此项不含持锁时间和后续工作，不能代表完整命令。

## 复测

在仓库根目录执行。以下命令在临时目录中展开基线，给旧代码添加同一份隔离基准，不切换工作分支。最后一条测试需要本机已安装并可正常执行 `validate` 和 `status`，只读取现有安装。

```sh
base=$(mktemp -d)
git archive c9040a3 | tar -x -C "$base"
cp src/tests/performance.rs "$base/src/tests/"
printf '\nmod performance;\n' >> "$base/src/tests/mod.rs"
(
  cd "$base" &&
  cargo build --release --locked &&
  cargo test --release --locked --bin ramdisk tests::performance -- --ignored --nocapture --test-threads=1
)
cargo test --release --locked --bin ramdisk tests::performance -- --ignored --nocapture --test-threads=1
RAMDISK_BASELINE="$base/target/release/ramdisk" cargo test --release --locked --test performance -- --ignored --nocapture
```

## 行为边界与回退

- 只有 `status` 使用共享锁。安装、配置保存、自动启动、启停和卸载仍互斥。收到 `NOTE_FUNLOCK` 后重新尝试加锁，无法订阅时继续定时重试，总超时仍为 30 秒。
- 依据 macOS `man 2 fcntl`，同一设备已执行 `fsync` 的数据可由后续一次 `F_FULLFSYNC` 一并刷新。安装和配置先同步所有临时文件，再依次原子替换。安装失败只回滚已替换的文件。用户服务文件仍单独降权写入。
- 运行记录按开机会话核验。使用 `F_BARRIERFSYNC` 保证写入顺序，返回时不保证数据已进入永久存储。设备不支持时回退到完整同步。配置、备份、程序和服务文件仍使用完整同步。
- 本次测试没有重新安装服务或重建本机的盘。仅在源码分支试用时，切回 `master` 并重新构建即可回退。若已经部署了分支版本，还需用原版程序执行 `setup` 恢复系统副本。
