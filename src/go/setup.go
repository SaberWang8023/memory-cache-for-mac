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

func (a *app) unregister(name string) (bool, error) {
	s := a.service(name)
	key := s.domain + "/" + label
	if _, err := a.system("launchctl", "print", key); err != nil {
		return false, nil
	}
	_, err := a.system("launchctl", "bootout", key)
	return err == nil, err
}

func (a *app) serviceOnline(name string) bool {
	if name != apfs {
		return true
	}
	_, err := a.system("launchctl", "print", a.service(name).domain)
	return err == nil
}

func (a *app) bootstrap(name string) error {
	s := a.service(name)
	_, err := a.system("launchctl", "bootstrap", s.domain, s.plist)
	return err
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
	if err = a.deploy(binary); err != nil {
		return err
	}
	fmt.Printf("已安装 Go 版，目标用户 %s，配置文件 %s\n", a.user, a.configFile)
	fmt.Println("自动启动由 launchd 执行，运行 ramdisk status 查看挂载结果。")
	return nil
}

// 持有管理锁时保存旧入口和服务定义。注册失败时先撤销新服务，
// 恢复文件后再启动先前已加载的服务，不触碰配置和挂载记录。
func (a *app) deploy(binary []byte) (err error) {
	var restore []func() error
	var stopped, started []string
	defer func() {
		if err == nil {
			return
		}
		var rollback error
		for _, name := range started {
			_, e := a.unregister(name)
			rollback = errors.Join(rollback, e)
		}
		for i := len(restore) - 1; i >= 0; i-- {
			rollback = errors.Join(rollback, restore[i]())
		}
		for _, name := range stopped {
			rollback = errors.Join(rollback, a.bootstrap(name))
		}
		if rollback != nil {
			err = errors.Join(err, fmt.Errorf("未能完整恢复原安装，%w", rollback))
		}
	}()
	backup := func(path string, user bool) error {
		info, e := os.Lstat(path)
		if os.IsNotExist(e) {
			restore = append(restore, func() error { return a.remove(user, path) })
			return nil
		}
		if e != nil {
			return e
		}
		if !info.Mode().IsRegular() {
			return fmt.Errorf("拒绝替换非普通文件 %s", path)
		}
		data, e := a.output(user, nil, "cat", path)
		if e != nil {
			return e
		}
		restore = append(restore, func() error {
			if user {
				return a.writeFile(true, path, data)
			}
			return atomicWrite(path, data, info.Mode().Perm())
		})
		return nil
	}
	if err = backup(a.executable(), false); err != nil {
		return err
	}
	if err = atomicWrite(a.executable(), binary, 0755); err != nil {
		return err
	}
	if _, err = os.Lstat(a.commandFile); os.IsNotExist(err) {
		if err = os.Symlink(a.executable(), a.commandFile); err != nil {
			return err
		}
		restore = append(restore, func() error { return a.remove(false, a.commandFile) })
	} else if err != nil {
		return err
	}
	for _, name := range backends {
		if err = backup(a.service(name).plist, name == apfs); err != nil {
			return err
		}
		if err = a.writeService(name); err != nil {
			return err
		}
	}
	for _, name := range backends {
		// 图形会话离线时，保留文件供下次登录加载。
		if !a.serviceOnline(name) {
			continue
		}
		loaded, e := a.unregister(name)
		if e != nil {
			return e
		}
		if loaded {
			stopped = append(stopped, name)
		}
		if err = a.bootstrap(name); err != nil {
			return err
		}
		started = append(started, name)
	}
	// 服务均注册成功后再清理旧脚本，清理中途失败也可以恢复。
	for _, file := range shellFiles {
		path := filepath.Join(a.base, file)
		if _, e := os.Lstat(path); os.IsNotExist(e) {
			continue
		}
		if err = backup(path, false); err != nil {
			return err
		}
		if err = a.remove(false, path); err != nil {
			return err
		}
	}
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
		if !a.serviceOnline(name) {
			continue
		}
		if _, err := a.unregister(name); err != nil {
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
	_ = syscall.Rmdir(filepath.Join(a.base, "user"))
	if purge {
		// 留有未知文件时必须保留归属，否则下一次安装无法确认目录的主人。
		entries, err := os.ReadDir(a.base)
		if err != nil {
			return err
		}
		for _, entry := range entries {
			switch entry.Name() {
			case "owner", "config.json", "config.json.bak", "config.json.invalid":
			default:
				return fmt.Errorf("已卸载，但仍有残留文件，保留归属和配置，请检查 %s", filepath.Join(a.base, entry.Name()))
			}
		}
		for _, file := range []string{a.configFile, a.configFile + ".bak", a.configFile + ".invalid", filepath.Join(a.base, "owner")} {
			if err := a.remove(false, file); err != nil {
				return err
			}
		}
		if err := os.Remove(a.base); err != nil {
			return err
		}
		fmt.Println("已卸载并清除配置与备份")
	} else {
		fmt.Printf("已卸载，配置保留在 %s\n", a.configFile)
	}
	return nil
}
