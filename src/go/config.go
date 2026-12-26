package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"unicode/utf8"

	defaults "github.com/SaberWang8023/ramdisk-for-mac/config"
)

const (
	tmpfs = "tmpfs"
	apfs  = "apfs"
)

var backends = []string{tmpfs, apfs}
var levels = map[string]int{"error": 0, "warn": 1, "info": 2, "debug": 3}

var example = defaults.Example

type diskConfig struct {
	Enabled              bool
	AutoStart            bool
	Size                 string
	MountPoint           string
	VolumeName           string
	ExcludeFromSpotlight bool
	Directories          []string
	dest                 string
	mib                  int64
}

type config struct {
	disks    map[string]*diskConfig
	logLevel string
	limit    int64
}

func (a *app) defaultJSON() ([]byte, error) {
	if a.hasTmpfs {
		return example, nil
	}
	// 按后端名称修改开关，避免依赖共享模板的缩进和字段顺序。
	var data map[string]any
	if err := json.Unmarshal(example, &data); err != nil {
		return nil, err
	}
	for _, name := range backends {
		disk, ok := data[name].(map[string]any)
		if !ok {
			return nil, fmt.Errorf("默认配置缺少 %s 对象", name)
		}
		disk["enabled"] = name == apfs
	}
	return json.MarshalIndent(data, "", "  ")
}

// 按原始键名读取对象，拒绝重复键、大小写变体、未知字段和 null。
func object(raw []byte, prefix string, visit func(string, json.RawMessage) error) error {
	d := json.NewDecoder(bytes.NewReader(raw))
	t, err := d.Token()
	if err != nil || t != json.Delim('{') {
		return fmt.Errorf("%s 应为 JSON 对象", strings.TrimSuffix(prefix, "."))
	}
	seen := map[string]bool{}
	for d.More() {
		t, err := d.Token()
		if err != nil {
			return err
		}
		key := t.(string)
		if seen[key] {
			return fmt.Errorf("重复字段 %s%s", prefix, key)
		}
		seen[key] = true
		var value json.RawMessage
		if err = d.Decode(&value); err != nil {
			return err
		}
		if string(value) == "null" {
			return fmt.Errorf("%s%s 不能为 null", prefix, key)
		}
		if err = visit(key, value); err != nil {
			return err
		}
	}
	return nil
}

func (c *config) overlay(data []byte) error {
	if !utf8.Valid(data) || !json.Valid(data) {
		return errors.New("JSON 格式错误，请使用 UTF-8 标准 JSON")
	}
	return object(data, "", func(name string, value json.RawMessage) error {
		if name == "logLevel" {
			if json.Unmarshal(value, &c.logLevel) != nil {
				return errors.New("logLevel 应为字符串")
			}
			return nil
		}
		disk, ok := c.disks[name]
		if !ok {
			return fmt.Errorf("未知字段 %s", name)
		}
		fields := map[string]any{
			"enabled":              &disk.Enabled,
			"autoStart":            &disk.AutoStart,
			"size":                 &disk.Size,
			"directories":          &disk.Directories,
			"excludeFromSpotlight": &disk.ExcludeFromSpotlight,
		}
		if name == tmpfs {
			fields["mountPoint"] = &disk.MountPoint
		} else {
			fields["volumeName"] = &disk.VolumeName
		}
		return object(value, name+".", func(key string, raw json.RawMessage) error {
			dst, ok := fields[key]
			if !ok {
				return fmt.Errorf("未知字段 %s.%s", name, key)
			}
			// 清空旧切片，防止 JSON null 复用已有目录名。
			if key == "directories" {
				disk.Directories = nil
			}
			if err := json.Unmarshal(raw, dst); err != nil {
				return fmt.Errorf("%s.%s 类型错误", name, key)
			}
			return nil
		})
	})
}

var sizePattern = regexp.MustCompile(`^[1-9][0-9]{0,11}[mMgG]$`)

func sizeMiB(s string, memory int64) (int64, error) {
	if s == "auto" {
		switch {
		case memory <= 16<<30:
			return 512, nil
		case memory <= 48<<30:
			return 1024, nil
		default:
			return 2048, nil
		}
	}
	if !sizePattern.MatchString(s) {
		return 0, errors.New("应为 auto 或正整数加 M/G，例如 512M、2G")
	}
	n, _ := strconv.ParseInt(s[:len(s)-1], 10, 64)
	if strings.HasSuffix(strings.ToUpper(s), "G") {
		n *= 1024
	}
	return n, nil
}

func validRelative(sub string) bool {
	if strings.ContainsFunc(sub, func(r rune) bool { return r < 32 || r == 127 || r == ':' }) {
		return false
	}
	for _, part := range strings.Split(sub, "/") {
		if strings.Trim(part, " ") == "" || part == "." || part == ".." || part == "~" || len(part) > 255 {
			return false
		}
	}
	return true
}

func (a *app) pathFor(name string, d *diskConfig) (string, error) {
	if name == apfs {
		v := d.VolumeName
		if !validRelative(v) || strings.Contains(v, "/") || strings.HasPrefix(v, "-") {
			return "", errors.New("apfs.volumeName 必须是单个卷名")
		}
		return filepath.Join(a.volumes, v), nil
	}
	sub, ok := strings.CutPrefix(d.MountPoint, "~/")
	if !ok {
		sub, ok = strings.CutPrefix(d.MountPoint, a.home+"/")
	}
	if !ok || !validRelative(sub) {
		return "", errors.New("tmpfs.mountPoint 必须位于目标用户家目录下")
	}
	return filepath.Join(a.home, sub), nil
}

func (c *config) capacity(mib int64) error {
	if mib > c.limit {
		return fmt.Errorf("tmpfs.size 和 apfs.size 合计 %d MiB，超过物理内存的 50%%", mib)
	}
	return nil
}

func (a *app) parse(data []byte, checkPaths bool) (*config, error) {
	c := &config{disks: map[string]*diskConfig{tmpfs: {}, apfs: {}}}
	template, err := a.defaultJSON()
	if err != nil {
		return nil, err
	}
	if err := c.overlay(template); err != nil {
		return nil, err
	}
	if err := c.overlay(data); err != nil {
		return nil, err
	}
	if _, ok := levels[c.logLevel]; !ok {
		return nil, errors.New("logLevel 应为 error/warn/info/debug")
	}
	mem, err := a.system("sysctl", "-n", "hw.memsize")
	if err != nil {
		return nil, err
	}
	memory, err := strconv.ParseInt(mem, 10, 64)
	if err != nil || memory <= 0 {
		return nil, errors.New("无法确定物理内存")
	}
	c.limit = memory / 2 / (1 << 20)
	var total int64
	for _, name := range backends {
		d := c.disks[name]
		d.dest, err = a.pathFor(name, d)
		if err != nil {
			return nil, err
		}
		if len(d.dest) >= 1024 {
			return nil, fmt.Errorf("%s 挂载路径过长", name)
		}
		if name == tmpfs && d.Enabled && !a.hasTmpfs {
			return nil, errors.New("tmpfs.enabled 需要系统提供 mount_tmpfs")
		}
		if d.Enabled && checkPaths {
			if err = a.checkMountPath(name, d.dest, false); err != nil {
				return nil, err
			}
		}
		for i, dir := range d.Directories {
			if !validRelative(dir) || len(d.dest)+1+len(dir) >= 1024 {
				return nil, fmt.Errorf("%s.directories[%d] 路径无效", name, i)
			}
		}
		d.mib, err = sizeMiB(d.Size, memory)
		if err != nil {
			return nil, fmt.Errorf("%s.size %w", name, err)
		}
		if d.Enabled {
			total += d.mib
		}
	}
	return c, c.capacity(total)
}

func (a *app) readConfig() ([]byte, error) {
	if err := a.protected(a.configFile, false); err != nil {
		return nil, err
	}
	return os.ReadFile(a.configFile)
}

func (a *app) load(check bool) (*config, error) {
	data, err := a.readConfig()
	if err != nil {
		return nil, err
	}
	return a.parse(data, check)
}
