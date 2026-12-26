package main

import (
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"syscall"
)

var diskID = regexp.MustCompile(`^/dev/disk[0-9]+$`)
var positive = regexp.MustCompile(`^[1-9][0-9]*$`)

type state struct {
	dest, disk, identity string
	mib                  int64
	pending              bool
}

func (a *app) statePath(name string) string {
	if name == apfs {
		return filepath.Join(a.base, "user", "apfs.state")
	}
	return filepath.Join(a.base, "tmpfs.state")
}

func (a *app) readBoot() error {
	id, err := a.system("sysctl", "-n", "kern.bootsessionuuid")
	if err != nil || id == "" {
		return errors.New("无法获取当前启动会话")
	}
	a.boot = id
	return nil
}

func (a *app) mountType(path string) (string, error) {
	table, err := a.system("mount")
	if err != nil {
		return "", err
	}
	for line := range strings.SplitSeq(table, "\n") {
		if strings.HasPrefix(line, "tmpfs on "+path+" (tmpfs,") || line == "tmpfs on "+path+" (tmpfs)" {
			return tmpfs, nil
		}
		if strings.Contains(line, " on "+path+" (") {
			return "other", nil
		}
	}
	// 在不区分大小写的文件系统上，路径拼写不同也可能指向相同挂载点。
	var here, parent syscall.Stat_t
	if err = syscall.Lstat(path, &here); err == syscall.ENOENT {
		return "", nil
	}
	if err != nil {
		return "", err
	}
	if err = syscall.Lstat(filepath.Dir(path), &parent); err != nil {
		return "", err
	}
	if here.Dev != parent.Dev {
		return "other", nil
	}
	return "", nil
}

func (a *app) available(path string) error {
	kind, err := a.mountType(path)
	if err != nil {
		return err
	}
	if kind != "" {
		return fmt.Errorf("挂载点已被占用 %s", path)
	}
	dir, err := os.OpenFile(path, syscall.O_DIRECTORY|syscall.O_NOFOLLOW, 0)
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		return err
	}
	defer dir.Close()
	if _, err = dir.Readdirnames(1); err == io.EOF {
		return nil
	}
	if err != nil {
		return err
	}
	return fmt.Errorf("拒绝覆盖非空目录 %s", path)
}

func (a *app) plist(doc, key, kind string) (string, error) {
	return a.run(false, []byte(doc), "plutil", "-extract", key, "raw", "-expect", kind, "-o", "-", "-")
}

func (a *app) count(doc, key string) (int, error) {
	s, err := a.plist(doc, key, "array")
	if err != nil {
		return 0, err
	}
	return strconv.Atoi(s)
}

func (a *app) verifyImage(disk string) error {
	doc, err := a.asUser("hdiutil", "info", "-plist")
	if err != nil {
		return err
	}
	n, err := a.count(doc, "images")
	if err != nil {
		return err
	}
	for i := range n {
		prefix := fmt.Sprintf("images.%d.", i)
		image, err := a.plist(doc, prefix+"image-path", "string")
		if err != nil || !strings.HasPrefix(image, "ram://") {
			continue
		}
		m, err := a.count(doc, prefix+"system-entities")
		if err != nil {
			continue
		}
		for j := range m {
			dev, err := a.plist(doc, fmt.Sprintf("%ssystem-entities.%d.dev-entry", prefix, j), "string")
			if err == nil && dev == disk {
				return nil
			}
		}
	}
	return fmt.Errorf("无法确认 %s 是 RAM 映像，拒绝分离", disk)
}

// 使用与 macOS stat -f '%d:%.9FB:%i' 相同的标识。
func fingerprint(info os.FileInfo) string {
	st := info.Sys().(*syscall.Stat_t)
	return fmt.Sprintf("%d:%d.%09d:%d", uint32(st.Dev), st.Birthtimespec.Sec, st.Birthtimespec.Nsec, st.Ino)
}

func (a *app) diskIdentity(name, dest, disk string) (string, error) {
	if name == tmpfs {
		kind, err := a.mountType(dest)
		if err != nil || kind != tmpfs {
			return "", fmt.Errorf("无法确认 tmpfs 挂载 %s", dest)
		}
		info, err := os.Lstat(dest)
		if err != nil {
			return "", err
		}
		if !info.IsDir() {
			return "", fmt.Errorf("挂载目录无效 %s", dest)
		}
		return fingerprint(info), nil
	}
	if !diskID.MatchString(disk) {
		return "", errors.New("无效的 RAM 设备标识")
	}
	doc, err := a.asUser("diskutil", "info", "-plist", dest)
	if err != nil {
		return "", err
	}
	// APFS 卷设备与创建时的物理 RAM 设备编号不同。
	for _, check := range [][3]string{{"MountPoint", "string", dest}, {"FilesystemType", "string", apfs}, {"APFSPhysicalStores", "array", "1"}} {
		val, err := a.plist(doc, check[0], check[1])
		if err != nil || val != check[2] {
			return "", fmt.Errorf("无法核实 APFS 的 %s", check[0])
		}
	}
	store, err := a.plist(doc, "APFSPhysicalStores.0.APFSPhysicalStore", "string")
	suffix, ok := strings.CutPrefix(store, filepath.Base(disk)+"s")
	if err != nil || !ok || !positive.MatchString(suffix) {
		return "", errors.New("APFS 底层设备不匹配")
	}
	uuid, err := a.plist(doc, "VolumeUUID", "string")
	if err != nil || uuid == "" || strings.ContainsAny(uuid, "\n\r") {
		return "", errors.New("无法核实 APFS 卷 UUID")
	}
	return uuid, nil
}

func (a *app) current(name string) (state, error) {
	var empty state
	f, err := os.OpenFile(a.statePath(name), os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if os.IsNotExist(err) {
		return empty, nil
	}
	if err != nil {
		return empty, err
	}
	defer f.Close()
	info, err := f.Stat()
	if err != nil || !info.Mode().IsRegular() || info.Size() > 16384 {
		return empty, errors.New("运行记录不是有效文件")
	}
	raw, err := io.ReadAll(io.LimitReader(f, 16385))
	if err != nil {
		return empty, err
	}
	fields := strings.Split(strings.TrimSuffix(string(raw), "\n"), "\n")
	pending := len(fields) == 6 && fields[5] == "pending"
	if len(fields) != 5 && !pending {
		return empty, fmt.Errorf("%s 运行记录损坏", name)
	}
	if fields[0] != a.boot {
		return empty, nil
	}
	dest, disk, size, token := fields[1], fields[2], fields[3], fields[4]
	if !positive.MatchString(size) || len(size) > 15 || (name == tmpfs && disk != "-") || (name == apfs && !diskID.MatchString(disk)) {
		return empty, fmt.Errorf("%s 运行记录损坏", name)
	}
	if err = a.checkMountPath(name, dest, false); err != nil {
		return empty, err
	}
	kind, err := a.mountType(dest)
	if err != nil {
		return empty, err
	}
	if kind == "" {
		if name == apfs {
			if _, err = os.Stat(disk); !os.IsNotExist(err) {
				return empty, fmt.Errorf("卷已离线，请先核对设备 %s 或重启系统", disk)
			}
		}
		return empty, nil
	}
	id, err := a.diskIdentity(name, dest, disk)
	if err != nil || id != token {
		return empty, fmt.Errorf("挂载身份已变化，拒绝操作 %s", dest)
	}
	mib, _ := strconv.ParseInt(size, 10, 64)
	return state{dest, disk, id, mib, pending}, nil
}

// 已完成的盘沿用五行记录，只有初始化期间追加第六行。
func (a *app) writeState(name string, s state) error {
	data := fmt.Sprintf("%s\n%s\n%s\n%d\n%s\n", a.boot, s.dest, s.disk, s.mib, s.identity)
	if s.pending {
		data += "pending\n"
	}
	return a.writeFile(name == apfs, a.statePath(name), []byte(data))
}

func (a *app) ownDisk(s state) error {
	// 对已核实的文件描述符修改权限，避免按路径再次打开。
	dir, err := os.OpenFile(s.dest, syscall.O_DIRECTORY|syscall.O_NOFOLLOW, 0)
	if err != nil {
		return err
	}
	defer dir.Close()
	info, err := dir.Stat()
	if err != nil || fingerprint(info) != s.identity {
		return errors.New("挂载身份已变化")
	}
	if err = dir.Chmod(0700); err != nil {
		return err
	}
	return dir.Chown(a.uid, -1)
}

func (a *app) prepare(name string, d *diskConfig, s state) error {
	if name == tmpfs {
		if err := a.ownDisk(s); err != nil {
			return err
		}
	}
	for _, sub := range d.Directories {
		if err := a.checkPath(d.dest, sub, true); err != nil {
			return err
		}
	}
	if !d.ExcludeFromSpotlight {
		return nil
	}
	if err := a.indexMarker(s.dest); err != nil {
		a.log("warn", "%s 未能创建索引标记", name)
	}
	id, err := a.diskIdentity(name, s.dest, s.disk)
	if err != nil || id != s.identity {
		return errors.New("挂载身份已变化")
	}
	if _, err = a.run(name == apfs, nil, "mdutil", "-i", "off", s.dest); err != nil {
		a.log("warn", "%s 未能关闭 Spotlight 索引", name)
	}
	return nil
}

// 先以目标用户创建空文件，只有标记不存在时才建立硬链接。
func (a *app) indexMarker(dest string) error {
	marker := filepath.Join(dest, ".metadata_never_index")
	if _, err := os.Lstat(marker); !os.IsNotExist(err) {
		return os.ErrExist
	}
	tmp, err := a.asUser("mktemp", filepath.Join(dest, ".index.XXXXXXXX"))
	if err != nil {
		return err
	}
	defer a.asUser("unlink", tmp)
	_, err = a.asUser("ln", "-h", tmp, marker)
	return err
}

func (a *app) attach(d *diskConfig) (string, error) {
	if _, err := os.Lstat(d.dest); err == nil {
		if _, err = a.asUser("rmdir", d.dest); err != nil {
			return "", err
		}
	} else if !os.IsNotExist(err) {
		return "", err
	}
	out, err := a.asUser("hdiutil", "attach", "-nomount", fmt.Sprintf("ram://%d", d.mib*2048))
	if err != nil {
		return "", err
	}
	fields := strings.Fields(out)
	if len(fields) == 0 || !diskID.MatchString(fields[0]) {
		return "", errors.New("未取得 RAM 设备标识")
	}
	disk := fields[0]
	if _, err = a.asUser("diskutil", "partitionDisk", disk, "GPT", "APFS", d.VolumeName, "0"); err != nil {
		_, cleanup := a.asUser("hdiutil", "detach", disk)
		return "", errors.Join(err, cleanup)
	}
	return disk, nil
}

func (a *app) startDisk(name string, d *diskConfig) (state, error) {
	a.log("debug", "%s 准备创建 %d MiB，目录数 %d", name, d.mib, len(d.Directories))
	var empty state
	if err := a.checkMountPath(name, d.dest, name == tmpfs); err != nil {
		return empty, err
	}
	if err := a.available(d.dest); err != nil {
		return empty, err
	}
	disk := "-"
	var err error
	if name == apfs {
		disk, err = a.attach(d)
	} else {
		_, err = a.system("mount_tmpfs", "-i", "-s", fmt.Sprintf("%dm", d.mib), d.dest)
	}
	if err != nil {
		return empty, err
	}
	token, err := a.diskIdentity(name, d.dest, disk)
	s := state{d.dest, disk, token, d.mib, true}
	if err == nil {
		err = a.writeState(name, s)
	}
	if err != nil {
		var cleanup error
		if name == apfs {
			_, cleanup = a.asUser("hdiutil", "detach", disk)
		} else if id, e := a.diskIdentity(name, d.dest, disk); e == nil && id == token {
			_, cleanup = a.system("umount", d.dest)
		}
		return empty, errors.Join(fmt.Errorf("%s 无法确认或记录挂载 %s，%w", name, d.dest, err), cleanup)
	}
	err = a.finishDisk(name, d, s)
	s.pending = err != nil
	return s, err
}

func (a *app) finishDisk(name string, d *diskConfig, s state) error {
	if d.dest != s.dest || d.mib != s.mib {
		return errors.New("初始化未完成，路径或容量已变化，请恢复原配置或使用 restart")
	}
	found, err := a.current(name)
	if err != nil || found != s {
		return fmt.Errorf("无法核实内存盘 %s", d.dest)
	}
	if err = a.prepare(name, d, s); err != nil {
		return err
	}
	s.pending = false
	if err = a.writeState(name, s); err != nil {
		return err
	}
	a.log("info", "%s 已启动 %d MiB %s", name, d.mib, d.dest)
	return nil
}

func (a *app) stopDisk(name string, previous state) error {
	s, err := a.current(name)
	if err != nil || s.dest == "" || s != previous {
		return fmt.Errorf("%s 状态已变化，取消卸载", name)
	}
	if name == apfs {
		if err = a.verifyImage(s.disk); err != nil {
			return err
		}
		_, err = a.asUser("hdiutil", "detach", s.disk)
	} else {
		_, err = a.system("umount", s.dest)
	}
	if err != nil {
		return err
	}
	if err = a.remove(name == apfs, a.statePath(name)); err != nil {
		return err
	}
	a.log("info", "%s 已停止 %s", name, s.dest)
	return nil
}
