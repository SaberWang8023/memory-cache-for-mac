package main

import (
	"bufio"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"slices"
	"strings"
	"syscall"
)

const usage = `用法
  ramdisk --version                      查看当前实现
  ramdisk config [--reset]               编辑或恢复配置
  ramdisk validate                       检查配置
  ramdisk status [tmpfs|apfs]            查看运行状态
  ramdisk start [tmpfs|apfs]             启动已启用的内存盘
  ramdisk stop [tmpfs|apfs] [--yes]      卸载内存盘，丢弃数据
  ramdisk restart [tmpfs|apfs] [--yes]   重建内存盘，丢弃数据`

func main() {
	syscall.Umask(0022)
	if err := newApp("/").cli(os.Args[1:]); err != nil {
		// 提权后的子命令已经向终端输出具体错误。
		if _, printed := err.(*exec.ExitError); !printed {
			fmt.Fprintln(os.Stderr, "错误："+err.Error())
		}
		os.Exit(1)
	}
}

func confirm(input *bufio.Reader, message string) error {
	fmt.Fprintln(os.Stderr, message+" 输入 yes 确认，其他输入取消。")
	answer, err := input.ReadString('\n')
	if err != nil || strings.TrimSpace(answer) != "yes" {
		return errors.New("操作已取消")
	}
	return nil
}

func (a *app) cli(args []string) error {
	if slices.Equal(args, []string{"--version"}) {
		fmt.Println("ramdisk (go)")
		return nil
	}
	if len(args) == 0 || slices.Contains([]string{"help", "--help", "-h"}, args[0]) {
		fmt.Println(usage)
		return nil
	}
	action, rest := args[0], args[1:]
	if action == "_install" || action == "_uninstall" {
		return a.setup(action, rest)
	}
	switch action {
	case "config", "_save", "validate", "start", "stop", "restart", "status", "_auto":
	default:
		return errors.New(usage)
	}
	if err := a.readOwner(); err != nil {
		return err
	}
	switch action {
	case "config":
		if len(rest) == 0 || slices.Equal(rest, []string{"--reset"}) {
			return a.edit(len(rest) == 1)
		}
	case "_save":
		if a.admin && len(rest) == 1 {
			data, err := io.ReadAll(os.Stdin)
			if err != nil {
				return err
			}
			return a.save(rest[0], data)
		}
	case "validate":
		if len(rest) == 0 {
			if _, err := a.load(true); err != nil {
				return err
			}
			fmt.Println("配置有效")
			return nil
		}
	case "start", "stop", "restart", "status", "_auto":
		var target string
		var yes bool
		for _, arg := range rest {
			switch {
			case slices.Contains(backends, arg) && target == "":
				target = arg
			case arg == "--yes" && !yes && (action == "stop" || action == "restart"):
				yes = true
			default:
				return errors.New(usage)
			}
		}
		if action == "_auto" && target == "" {
			return errors.New(usage)
		}
		if action == "_auto" && target == tmpfs && !a.admin {
			return errors.New("tmpfs 自动启动需要系统服务")
		}
		err := a.manage(action, target, yes)
		if err == errNeedAdmin {
			// manage 已释放锁，提权后重新核对配置和挂载。
			return a.elevate(os.Stdin, args...)
		}
		return err
	}
	return errors.New(usage)
}

func showStatus(name string, s state, d *diskConfig) {
	actual, enabled := "未运行", "已禁用"
	if d.Enabled {
		enabled = "已启用"
	}
	if s.dest != "" {
		actual = fmt.Sprintf("运行中 %d MiB %s", s.mib, s.dest)
		if s.pending {
			actual += "（初始化未完成）"
		}
	}
	fmt.Printf("%s %s，配置%s %d MiB %s\n", name, actual, enabled, d.mib, d.dest)
}

var errNeedAdmin = errors.New("操作 tmpfs 需要管理员权限")

func (a *app) manage(action, target string, yes bool) error {
	lock, err := a.lock()
	if err != nil {
		return err
	}
	defer lock.Close()
	check := action != "stop" && action != "status"
	c, err := a.load(check)
	if err != nil && action != "stop" {
		return err
	}
	// 停盘时配置仅用于日志级别，卸载依据来自独立的运行记录。
	if err == nil {
		a.level = c.logLevel
	} else {
		c = &config{}
	}
	if err = a.readBoot(); err != nil {
		return err
	}
	if action == "_auto" {
		d := c.disks[target]
		if !d.Enabled || !d.AutoStart {
			return nil
		}
		action = "start"
	} else if action == "start" && target != "" && !c.disks[target].Enabled {
		return fmt.Errorf("%s 已禁用", target)
	}

	// 在确认卸载前核对所有相关挂载，包括未选中的另一块盘的实际容量。
	states := map[string]state{}
	var total int64
	for _, name := range backends {
		if !check && target != "" && target != name {
			continue
		}
		s, err := a.current(name)
		if err != nil {
			return fmt.Errorf("无法核实 %s 运行状态，%w", name, err)
		}
		states[name] = s
		total += s.mib
	}
	var stopping, starting, resuming, paths, failed []string
	for _, name := range backends {
		if target != "" && target != name {
			continue
		}
		s, d := states[name], c.disks[name]
		if action == "status" {
			showStatus(name, s, d)
			continue
		}
		if action != "stop" && d.Enabled {
			if action == "start" && s.dest != "" {
				if s.pending {
					resuming = append(resuming, name)
				} else {
					a.log("info", "%s 已在运行 %s，如需应用配置请使用 restart", name, s.dest)
				}
				continue
			}
			if s.dest != d.dest {
				if err = a.available(d.dest); err != nil {
					a.log("error", "%s %v", name, err)
					failed = append(failed, name)
					continue
				}
			}
			starting = append(starting, name)
			total += d.mib
		}
		if (action == "restart" || action == "stop") && s.dest != "" {
			stopping = append(stopping, name)
			paths = append(paths, s.dest)
			total -= s.mib
		}
	}
	if len(starting) > 0 {
		if err = c.capacity(total); err != nil {
			return err
		}
	}
	if !a.admin && (slices.Contains(starting, tmpfs) || slices.Contains(stopping, tmpfs) || slices.Contains(resuming, tmpfs)) {
		return errNeedAdmin
	}
	if len(stopping) > 0 && !yes {
		if err = confirm(bufio.NewReader(os.Stdin), "即将卸载 "+strings.Join(paths, "、")+"，盘内全部数据将永久丢失。"); err != nil {
			return err
		}
	}
	for _, name := range stopping {
		if err = a.stopDisk(name, states[name]); err != nil {
			a.log("error", "%s 无法卸载，%v", name, err)
			failed = append(failed, name)
		} else {
			delete(states, name)
		}
	}
	for _, name := range resuming {
		if err = a.finishDisk(name, c.disks[name], states[name]); err != nil {
			a.log("error", "%s 初始化失败，%v", name, err)
			failed = append(failed, name)
		}
	}
	for _, name := range starting {
		if slices.Contains(failed, name) {
			continue
		}
		d := c.disks[name]
		// 忙碌的盘可能没有释放容量，执行前再按实际状态检查。
		err = c.capacity(states[tmpfs].mib + states[apfs].mib + d.mib)
		if err == nil {
			states[name], err = a.startDisk(name, d)
		}
		if err != nil {
			a.log("error", "%s 启动失败，%v", name, err)
			failed = append(failed, name)
		}
	}
	if len(failed) > 0 {
		return fmt.Errorf("以下后端执行失败 %s", strings.Join(failed, "、"))
	}
	return nil
}
