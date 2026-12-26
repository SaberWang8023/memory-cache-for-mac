package main

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"time"
)

const label = "com.local.ramdisk"
const systemPath = "/usr/bin:/bin:/usr/sbin:/sbin"

type app struct {
	base, configFile, volumes, commandFile, library, users string
	uid                                                    int
	user, home, boot, level                                string
	rootUID                                                int
	admin, hasTmpfs                                        bool
	command                                                func(string, ...string) *exec.Cmd
}

func newApp(root string) *app {
	lib := filepath.Join(root, "Library")
	base := filepath.Join(lib, "Application Support/Ramdisk")
	return &app{
		base:        base,
		configFile:  filepath.Join(base, "config.json"),
		volumes:     filepath.Join(root, "Volumes"),
		commandFile: filepath.Join(root, "usr/local/bin/ramdisk"),
		library:     lib,
		users:       filepath.Join(root, "Users"),
		admin:       os.Geteuid() == 0,
		hasTmpfs:    syscall.Access("/sbin/mount_tmpfs", 1) == nil,
		command:     systemCommand,
		level:       "info",
	}
}

func systemCommand(name string, args ...string) *exec.Cmd {
	// 管理员执行的命令只从系统目录解析，编辑器单独以普通用户的环境启动。
	for _, dir := range filepath.SplitList(systemPath) {
		full := filepath.Join(dir, name)
		if syscall.Access(full, 1) == nil {
			cmd := exec.Command(full, args...)
			cmd.Env = append(os.Environ(), "PATH="+systemPath, "LC_ALL=en_US.UTF-8")
			return cmd
		}
	}
	return exec.Command("/usr/bin/"+name, args...)
}

func (a *app) run(asUser bool, input []byte, name string, args ...string) (string, error) {
	out, err := a.output(asUser, input, name, args...)
	return strings.TrimSuffix(string(out), "\n"), err
}

// 备份程序和服务定义时保留全部原始字节。
func (a *app) output(asUser bool, input []byte, name string, args ...string) ([]byte, error) {
	if asUser && a.admin {
		args = append([]string{"-n", "-H", "-u", "#" + strconv.Itoa(a.uid), "--", name}, args...)
		name = "sudo"
	}
	cmd := a.command(name, args...)
	cmd.Stdin = bytes.NewReader(input)
	out, err := cmd.Output()
	if err != nil {
		var ex *exec.ExitError
		if errors.As(err, &ex) && len(ex.Stderr) > 0 {
			return nil, fmt.Errorf("%s 执行失败，%s", name, strings.TrimSpace(string(ex.Stderr)))
		}
		return nil, fmt.Errorf("%s 执行失败，%w", name, err)
	}
	return out, nil
}

func (a *app) system(name string, args ...string) (string, error) {
	return a.run(false, nil, name, args...)
}

func (a *app) asUser(name string, args ...string) (string, error) {
	return a.run(true, nil, name, args...)
}

func (a *app) elevate(in io.Reader, args ...string) error {
	cmd := a.command("sudo", append([]string{filepath.Join(a.base, "ramdisk")}, args...)...)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = in, os.Stdout, os.Stderr
	return cmd.Run()
}

func (a *app) log(level, format string, args ...any) {
	if levels[level] > levels[a.level] {
		return
	}
	w := os.Stdout
	if level == "warn" || level == "error" {
		w = os.Stderr
	}
	fmt.Fprintf(w, "[%s] %s\n", level, fmt.Sprintf(format, args...))
}

func (a *app) protected(path string, dir bool) error {
	info, err := os.Lstat(path)
	if err != nil {
		return err
	}
	if (dir && !info.IsDir()) || (!dir && !info.Mode().IsRegular()) || int(info.Sys().(*syscall.Stat_t).Uid) != a.rootUID || info.Mode().Perm()&0022 != 0 {
		return fmt.Errorf("必须由 root 持有且组和其他用户不可写 %s", path)
	}
	return nil
}

func (a *app) readOwner() error {
	if err := a.protected(a.base, true); err != nil {
		return err
	}
	file := filepath.Join(a.base, "owner")
	if err := a.protected(file, false); err != nil {
		return err
	}
	raw, err := os.ReadFile(file)
	if err != nil {
		return err
	}
	parts := strings.Split(strings.TrimSuffix(string(raw), "\n"), "\n")
	if len(parts) != 3 {
		return errors.New("安装归属记录无效")
	}
	uid, err := strconv.Atoi(parts[0])
	if err != nil || uid <= 0 {
		return errors.New("安装归属记录无效")
	}
	actor := os.Geteuid()
	if a.admin {
		actor = 0
		if s := os.Getenv("SUDO_UID"); s != "" {
			actor, err = strconv.Atoi(s)
		}
	}
	if err != nil || (actor != 0 && actor != uid) {
		return errors.New("仅允许安装时指定的用户管理内存盘")
	}
	return a.setOwner(uid, parts[1], parts[2])
}

func (a *app) setOwner(uid int, name, home string) error {
	actual, err := a.system("id", "-u", name)
	if err != nil || actual != strconv.Itoa(uid) || uid <= 0 {
		return errors.New("目标账户无效")
	}
	resolved, err := filepath.EvalSymlinks(home)
	if err != nil || resolved != home || !strings.HasPrefix(home, a.users+"/") || strings.ContainsAny(home, "\r\n") {
		return errors.New("目标用户家目录无效")
	}
	a.uid, a.user, a.home = uid, name, home
	return nil
}

func (a *app) lock() (*os.File, error) {
	f, err := os.OpenFile(filepath.Join(a.base, "lock"), os.O_RDWR|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, err
	}
	until := time.Now().Add(30 * time.Second)
	// 与原有管理脚本共享同一种 POSIX 记录锁，关闭描述符即可释放。
	lock := syscall.Flock_t{Type: syscall.F_WRLCK, Whence: io.SeekStart}
	for {
		err = syscall.FcntlFlock(f.Fd(), syscall.F_SETLK, &lock)
		if err == nil {
			return f, nil
		}
		if (err != syscall.EAGAIN && err != syscall.EACCES) || time.Now().After(until) {
			f.Close()
			return nil, fmt.Errorf("无法取得管理锁，请稍后重试，%w", err)
		}
		time.Sleep(100 * time.Millisecond)
	}
}

func atomicWrite(path string, data []byte, mode os.FileMode) error {
	info, err := os.Lstat(path)
	if err == nil && !info.Mode().IsRegular() {
		return fmt.Errorf("拒绝替换非普通文件 %s", path)
	}
	if err != nil && !os.IsNotExist(err) {
		return err
	}
	f, err := os.CreateTemp(filepath.Dir(path), ".ramdisk-*")
	if err != nil {
		return err
	}
	defer os.Remove(f.Name())
	if _, err = f.Write(data); err == nil {
		err = f.Chmod(mode)
	}
	if err == nil {
		err = f.Sync()
	}
	if closeErr := f.Close(); err == nil {
		err = closeErr
	}
	if err != nil {
		return err
	}
	return os.Rename(f.Name(), path)
}

// 用户可写目录中的临时文件和重命名必须以目标用户权限操作。
func (a *app) writeFile(asUser bool, path string, data []byte) error {
	if !asUser || !a.admin {
		return atomicWrite(path, data, 0644)
	}
	tmp, err := a.asUser("mktemp", filepath.Join(filepath.Dir(path), ".ramdisk.XXXXXXXX"))
	if err != nil {
		return err
	}
	if _, err = a.run(true, data, "tee", tmp); err == nil {
		_, err = a.asUser("chmod", "644", tmp)
	}
	if err == nil {
		_, err = a.asUser("mv", "-f", tmp, path)
	}
	if err != nil {
		a.asUser("unlink", tmp)
	}
	return err
}

func (a *app) checkMountPath(name, dest string, create bool) error {
	base := a.home
	if name == apfs {
		base = a.volumes
	}
	sub, ok := strings.CutPrefix(dest, base+"/")
	if !ok || !validRelative(sub) || (name == apfs && strings.Contains(sub, "/")) {
		return fmt.Errorf("挂载路径无效 %s", dest)
	}
	return a.checkPath(base, sub, create)
}

func (a *app) checkPath(base, sub string, create bool) error {
	info, err := os.Lstat(base)
	if err != nil || !info.IsDir() {
		return fmt.Errorf("根目录不安全 %s", base)
	}
	current := base
	for _, part := range strings.Split(sub, "/") {
		current = filepath.Join(current, part)
		info, err = os.Lstat(current)
		if os.IsNotExist(err) {
			if !create {
				return nil
			}
			if _, err = a.asUser("mkdir", "-m", "700", current); err != nil {
				return err
			}
			continue
		}
		if err != nil {
			return err
		}
		if info.Mode()&os.ModeSymlink != 0 {
			return fmt.Errorf("拒绝符号链接 %s", current)
		}
		if !info.IsDir() {
			return fmt.Errorf("已有同名文件 %s", current)
		}
	}
	return nil
}
