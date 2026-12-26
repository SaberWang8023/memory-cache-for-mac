package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
)

const setupUsage = "用法：sudo ./install.sh go 或 sudo ./uninstall.sh [--purge]"

var shellFiles = []string{"common.zsh", "config.zsh", "disks.zsh", "config.example.json"}

func (a *app) setup(action string, args []string) error {
	if len(args) == 1 && (args[0] == "--help" || args[0] == "-h") {
		fmt.Println(setupUsage)
		return nil
	}
	purge := action == "_uninstall" && len(args) == 1 && args[0] == "--purge"
	if len(args) > 0 && !purge {
		return errors.New(setupUsage)
	}
	name := os.Getenv("SUDO_USER")
	uid, err := strconv.Atoi(os.Getenv("SUDO_UID"))
	if !a.admin || name == "" || err != nil || uid <= 0 {
		return errors.New("请由目标用户通过 sudo 执行")
	}
	info, err := a.system("dscl", ".", "-read", "/Users/"+name, "NFSHomeDirectory")
	if err != nil {
		return err
	}
	home := strings.TrimPrefix(info, "NFSHomeDirectory: ")
	if err = a.setOwner(uid, name, home); err != nil {
		return err
	}
	if target, err := os.Readlink(a.commandFile); !os.IsNotExist(err) && (err != nil || target != a.executable()) {
		return fmt.Errorf("已有其他命令，拒绝覆盖 %s", a.commandFile)
	}
	if action == "_install" {
		return a.install()
	}
	return a.uninstall(purge)
}

func (a *app) executable() string { return filepath.Join(a.base, "ramdisk") }

type service struct {
	domain, plist, logs string
}

func (a *app) service(name string) service {
	lib, folder, domain := a.library, "LaunchDaemons", "system"
	if name == apfs {
		lib, folder, domain = filepath.Join(a.home, "Library"), "LaunchAgents", "gui/"+strconv.Itoa(a.uid)
	}
	return service{domain, filepath.Join(lib, folder, label+".plist"), filepath.Join(lib, "Logs")}
}

func (a *app) writeService(name string) error {
	s := a.service(name)
	spec := map[string]any{
		"Label":             label,
		"ProgramArguments":  []string{a.executable(), "_auto", name},
		"RunAtLoad":         true,
		"StandardOutPath":   filepath.Join(s.logs, "memory-cache.log"),
		"StandardErrorPath": filepath.Join(s.logs, "memory-cache.err.log"),
	}
	data, err := json.Marshal(spec)
	if err != nil {
		return err
	}
	xml, err := a.run(false, data, "plutil", "-convert", "xml1", "-o", "-", "-")
	if err != nil {
		return err
	}
	if _, err = a.run(name == apfs, nil, "mkdir", "-p", filepath.Dir(s.plist), s.logs); err != nil {
		return err
	}
	return a.writeFile(name == apfs, s.plist, []byte(xml+"\n"))
}

func (a *app) register(name string, load bool) error {
	s := a.service(name)
	// 图形会话尚未建立时，由 launchd 在下次登录时加载用户服务。
	if name == apfs {
		if _, err := a.system("launchctl", "print", s.domain); err != nil {
			return nil
		}
	}
	key := s.domain + "/" + label
	if _, err := a.system("launchctl", "print", key); err == nil {
		if _, err = a.system("launchctl", "bootout", key); err != nil {
			return err
		}
	}
	if load {
		_, err := a.system("launchctl", "bootstrap", s.domain, s.plist)
		return err
	}
	return nil
}

func (a *app) install() error {
	if err := os.MkdirAll(a.base, 0755); err != nil {
		return err
	}
	if err := a.protected(a.base, true); err != nil {
		return err
	}
	owner := filepath.Join(a.base, "owner")
	if _, err := os.Lstat(owner); os.IsNotExist(err) {
		entries, err := os.ReadDir(a.base)
		if err != nil {
			return err
		}
		if len(entries) != 0 {
			return errors.New("安装归属不明，拒绝接管")
		}
		f, err := os.OpenFile(owner, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0644)
		if err != nil {
			return err
		}
		_, err = fmt.Fprintf(f, "%d\n%s\n%s\n", a.uid, a.user, a.home)
		if err = errors.Join(err, f.Close()); err != nil {
			return err
		}
	}
	if err := a.readOwner(); err != nil {
		return err
	}
	lockPath := filepath.Join(a.base, "lock")
	f, err := os.OpenFile(lockPath, os.O_CREATE|os.O_RDWR|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0600)
	if err != nil {
		return err
	}
	if err = f.Chown(a.uid, -1); err == nil {
		err = f.Chmod(0600)
	}
	if err = errors.Join(err, f.Close()); err != nil {
		return err
	}
	lock, err := a.lock()
	if err != nil {
		return err
	}
	defer lock.Close()
	if _, err = os.Lstat(a.configFile); os.IsNotExist(err) {
		template, err := a.defaultJSON()
		if err != nil {
			return err
		}
		if err = atomicWrite(a.configFile, template, 0644); err != nil {
			return err
		}
	}
	if _, err = a.load(true); err != nil {
		return err
	}
	stateDir := filepath.Join(a.base, "user")
	if err = os.MkdirAll(stateDir, 0755); err != nil {
		return err
	}
	if info, err := os.Lstat(stateDir); err != nil || !info.IsDir() {
		return errors.New("运行状态目录不安全")
	}
	if err = os.Chown(stateDir, a.uid, -1); err != nil {
		return err
	}
	if err = os.MkdirAll(filepath.Dir(a.commandFile), 0755); err != nil {
		return err
	}
	self, err := os.Executable()
	if err != nil {
		return err
	}
	binary, err := os.ReadFile(self)
	if err != nil {
		return err
	}
	if err = atomicWrite(a.executable(), binary, 0755); err != nil {
		return err
	}
	if _, err = os.Lstat(a.commandFile); os.IsNotExist(err) {
		if err = os.Symlink(a.executable(), a.commandFile); err != nil {
			return err
		}
	}
	for _, name := range backends {
		if err = a.writeService(name); err != nil {
			return err
		}
	}
	for _, name := range backends {
		if err = a.register(name, true); err != nil {
			return err
		}
	}
	// 替换命令和服务后，再清理旧实现的程序文件。配置和运行记录共用。
	for _, file := range shellFiles {
		if err = a.remove(false, filepath.Join(a.base, file)); err != nil {
			return err
		}
	}
	fmt.Printf("已安装 Go 版，目标用户 %s，配置文件 %s\n", a.user, a.configFile)
	fmt.Println("自动启动由 launchd 执行，运行 ramdisk status 查看挂载结果。")
	return nil
}

func (a *app) remove(asUser bool, path string) error {
	if _, err := os.Lstat(path); os.IsNotExist(err) {
		return nil
	} else if err != nil {
		return err
	}
	if asUser && a.admin {
		_, err := a.asUser("unlink", path)
		return err
	}
	return os.Remove(path)
}

func (a *app) uninstall(purge bool) error {
	if err := a.readOwner(); err != nil {
		return err
	}
	if _, err := os.Lstat(filepath.Join(a.base, "lock")); !os.IsNotExist(err) {
		lock, err := a.lock()
		if err != nil {
			return err
		}
		defer lock.Close()
	}
	if err := a.readBoot(); err != nil {
		return err
	}
	for _, name := range backends {
		s, err := a.current(name)
		if err != nil {
			return fmt.Errorf("无法核实 %s 运行状态，%w", name, err)
		}
		if s.dest != "" {
			return fmt.Errorf("%s 正在运行，请先执行 ramdisk stop", name)
		}
	}
	for _, name := range backends {
		if err := a.register(name, false); err != nil {
			return err
		}
	}
	for _, name := range backends {
		s := a.service(name)
		for _, file := range []string{s.plist, a.statePath(name), filepath.Join(s.logs, "memory-cache.log"), filepath.Join(s.logs, "memory-cache.err.log")} {
			if err := a.remove(name == apfs, file); err != nil {
				return err
			}
		}
	}
	if err := a.remove(false, a.commandFile); err != nil {
		return err
	}
	for _, file := range append([]string{"ramdisk", "lock"}, shellFiles...) {
		if err := a.remove(false, filepath.Join(a.base, file)); err != nil {
			return err
		}
	}
	// 仅删除空目录，不递归清理用户文件。
	os.Remove(filepath.Join(a.base, "user"))
	if purge {
		for _, file := range []string{a.configFile, a.configFile + ".bak", a.configFile + ".invalid", filepath.Join(a.base, "owner")} {
			if err := a.remove(false, file); err != nil {
				return err
			}
		}
		os.Remove(a.base)
		fmt.Println("已卸载并清除配置与备份")
	} else {
		fmt.Printf("已卸载，配置保留在 %s\n", a.configFile)
	}
	return nil
}
