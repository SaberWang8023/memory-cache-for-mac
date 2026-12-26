package main

import (
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

func testApp(t *testing.T) *app {
	t.Helper()
	a := newApp(t.TempDir())
	a.home = filepath.Join(a.users, "测试 用户")
	a.rootUID = os.Geteuid()
	a.hasTmpfs = true
	for _, dir := range []string{a.base, a.home, a.volumes} {
		if err := os.MkdirAll(dir, 0755); err != nil {
			t.Fatal(err)
		}
	}
	return a
}

func TestConfigDefaults(t *testing.T) {
	a := testApp(t)
	for _, has := range []bool{true, false} {
		a.hasTmpfs = has
		c, err := a.parse([]byte("{}"), true)
		if err != nil {
			t.Fatal(err)
		}
		if c.disks[tmpfs].Enabled != has || c.disks[apfs].Enabled == has || c.logLevel != "info" {
			t.Fatalf("默认后端有误，tmpfs 可用=%t", has)
		}
		for _, d := range c.disks {
			if !d.AutoStart || !d.ExcludeFromSpotlight || d.Size != "auto" || !slices.Equal(d.Directories, []string{"Downloads", "Cache/Chrome", "Cache/Music"}) {
				t.Errorf("默认值有误 %+v", d)
			}
		}
	}
}

func TestStrictConfig(t *testing.T) {
	a := testApp(t)
	for _, raw := range []string{
		`{"tmpfs":{"size":"3G","s\u0069ze":"4G"}}`,
		`{"tmpfs":{"Enabled":true}}`, `{"apfs":{"mountPoint":"~/tmp"}}`,
		`{"tmpfs":{"directories":[null]}}`, `{"tmpfs":{"directories":["\u0000"]}}`,
		`{"apfs":{"volumeName":"-option"}}`, `{"logLevel":"debug"}{}`,
		`{"tmpfs":{"directories":["` + strings.Repeat("中", 86) + `"]}}`,
	} {
		if _, err := a.parse([]byte(raw), true); err == nil {
			t.Errorf("应当拒绝 %s", raw)
		}
	}
}

func TestSizes(t *testing.T) {
	for _, tc := range []struct{ memory, want int64 }{
		{16 << 30, 512}, {16<<30 + 1, 1024}, {48 << 30, 1024}, {48<<30 + 1, 2048},
	} {
		got, err := sizeMiB("auto", tc.memory)
		if err != nil || got != tc.want {
			t.Errorf("内存 %d，得到 %d，预期 %d", tc.memory, got, tc.want)
		}
	}
	for _, s := range []string{"08G", "0m", "18446744073709551616M", "1e3M", "2.5G", "4T"} {
		if _, err := sizeMiB(s, 0); err == nil {
			t.Errorf("应拒绝 %s", s)
		}
	}
}

func TestEditorArgs(t *testing.T) {
	got, err := editorArgs(`"/Applications/My Editor" --wait 'a b' $(whoami)`)
	if err != nil || !slices.Equal(got, []string{"/Applications/My Editor", "--wait", "a b", "$(whoami)"}) {
		t.Fatal(got, err)
	}
	if _, err = editorArgs(`"缺少引号`); err == nil {
		t.Fatal("应拒绝未配对的引号")
	}
}

func TestExistingFingerprint(t *testing.T) {
	dir := t.TempDir()
	info, err := os.Lstat(dir)
	if err != nil {
		t.Fatal(err)
	}
	expected, err := exec.Command("/usr/bin/stat", "-f", "%d:%.9FB:%i", dir).Output()
	if err != nil {
		t.Fatal(err)
	}
	if got := fingerprint(info); got != strings.TrimSpace(string(expected)) {
		t.Fatalf("与原挂载标识不一致 %s / %s", got, expected)
	}
}

func TestSymlinkRefusal(t *testing.T) {
	a := testApp(t)
	victim := filepath.Join(a.home, "文件")
	if err := os.WriteFile(victim, []byte("原文"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(victim, a.configFile); err != nil {
		t.Fatal(err)
	}
	if _, err := a.readConfig(); err == nil {
		t.Fatal("不应读取软链接")
	}
	if err := atomicWrite(a.configFile, []byte("覆盖"), 0644); err == nil {
		t.Fatal("不应覆盖软链接")
	}
	if err := os.Symlink(victim, a.statePath(tmpfs)); err != nil {
		t.Fatal(err)
	}
	if _, err := a.current(tmpfs); err == nil {
		t.Fatal("不应跟随状态文件软链接")
	}
	if got, _ := os.ReadFile(victim); string(got) != "原文" {
		t.Fatal("原文件被修改")
	}
}

func TestStaleEditor(t *testing.T) {
	a := testApp(t)
	for _, file := range []string{a.configFile, filepath.Join(a.base, "lock")} {
		if err := os.WriteFile(file, []byte("{}"), 0600); err != nil {
			t.Fatal(err)
		}
	}
	if err := a.save(digest([]byte("旧内容")), example); err == nil || !strings.Contains(err.Error(), "其他进程") {
		t.Fatal(err)
	}
	if _, err := os.Stat(a.configFile + ".bak"); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("冲突时不应覆盖备份")
	}
}

func TestSharedLock(t *testing.T) {
	a := testApp(t)
	file := filepath.Join(a.base, "lock")
	if err := os.WriteFile(file, nil, 0600); err != nil {
		t.Fatal(err)
	}
	lock, err := a.lock()
	if err != nil {
		t.Fatal(err)
	}
	probe := func() error {
		return exec.Command("/bin/zsh", "-fc", `zmodload zsh/system && zsystem flock -t 0.1 "$1"`, "_", file).Run()
	}
	defer lock.Close()
	if probe() == nil {
		t.Fatal("另一进程不应能同时取得同一把锁")
	}
	if err = lock.Close(); err != nil {
		t.Fatal(err)
	}
	if err = probe(); err != nil {
		t.Fatal("关闭文件后锁未释放", err)
	}
}

func TestIndexMarker(t *testing.T) {
	a := testApp(t)
	a.admin = false
	if err := a.indexMarker(a.home); err != nil {
		t.Fatal(err)
	}
	file := filepath.Join(a.home, ".metadata_never_index")
	if err := os.WriteFile(file, []byte("保留"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := a.indexMarker(a.home); err == nil {
		t.Fatal("已有标记不应被重新创建")
	}
	if got, err := os.ReadFile(file); err != nil || string(got) != "保留" {
		t.Fatal(err)
	}
}

func TestPlistRoundTrip(t *testing.T) {
	a := testApp(t)
	a.admin = false
	a.uid = os.Geteuid()
	for _, name := range backends {
		if err := a.writeService(name); err != nil {
			t.Fatal(err)
		}
		s := a.service(name)
		data, err := os.ReadFile(s.plist)
		if err != nil {
			t.Fatal(err)
		}
		for key, want := range map[string]string{"Label": label, "ProgramArguments.0": a.executable(), "ProgramArguments.1": "_auto", "ProgramArguments.2": name, "StandardOutPath": s.logs + "/memory-cache.log", "StandardErrorPath": s.logs + "/memory-cache.err.log"} {
			if got, err := a.plist(string(data), key, "string"); err != nil || got != want {
				t.Errorf("%s 字段 %s 得到 %q，预期 %q，%v", name, key, got, want, err)
			}
		}
		if got, err := a.plist(string(data), "RunAtLoad", "bool"); err != nil || got != "true" {
			t.Fatal("服务未设置自动加载", err)
		}
	}
}
