package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
)

// 测试二进制也作为临时安装源。生产构建不包含任何环境变量覆盖或模拟命令。
func TestMain(m *testing.M) {
	root := os.Getenv("RAMDISK_TEST_ROOT")
	if root == "" {
		os.Exit(m.Run())
	}
	if _, err := os.Stat(filepath.Join(root, "isolated-test")); err != nil || os.Geteuid() == 0 || !filepath.IsAbs(root) {
		os.Exit(99)
	}
	a := newApp(root)
	a.rootUID = os.Geteuid()
	a.admin = os.Getenv("test_admin") == "yes"
	_, err := os.Stat(filepath.Join(root, "no-tmpfs"))
	a.hasTmpfs = os.IsNotExist(err)
	a.command = func(name string, args ...string) *exec.Cmd {
		const mock = `root=$RAMDISK_TEST_ROOT
volumes=$root/Volumes
source "$root/mock.zsh" || exit 99
"$@"`
		switch name {
		case "sudo", "dscl", "sysctl", "launchctl", "mount", "mount_tmpfs", "umount", "mdutil", "hdiutil", "diskutil", "mkdir":
			return exec.Command("/bin/zsh", append([]string{"-fc", mock, "_", name}, args...)...)
		default:
			return systemCommand(name, args...)
		}
	}
	if err = a.cli(os.Args[1:]); err != nil {
		fmt.Fprintln(os.Stderr, "错误："+err.Error())
		os.Exit(1)
	}
	os.Exit(0)
}
