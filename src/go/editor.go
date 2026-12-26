package main

import (
	"bufio"
	"bytes"
	"crypto/sha256"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
)

func digest(data []byte) string { return fmt.Sprintf("%x", sha256.Sum256(data)) }

func (a *app) save(original string, data []byte) error {
	lock, err := a.lock()
	if err != nil {
		return err
	}
	defer lock.Close()
	old, err := a.readConfig()
	if err != nil {
		return err
	}
	if digest(old) != original {
		return errors.New("配置已被其他进程修改，请重新编辑")
	}
	if _, err = a.parse(data, true); err != nil {
		return err
	}
	backup := a.configFile + ".bak"
	if _, err = a.parse(old, false); err != nil {
		backup = a.configFile + ".invalid"
	}
	if err = atomicWrite(backup, old, 0644); err != nil {
		return err
	}
	if err = atomicWrite(a.configFile, data, 0644); err != nil {
		return err
	}
	fmt.Printf("配置已保存，原文件备份到 %s。下次创建时生效。\n", backup)
	return nil
}

// 只拆分参数和引号，绝不把编辑器设置作为脚本执行。
func editorArgs(s string) ([]string, error) {
	if s == "" {
		s = "nano"
	}
	var args []string
	var word strings.Builder
	var quote rune
	var escape, started bool
	for _, r := range s {
		switch {
		case escape:
			word.WriteRune(r)
			escape = false
		case r == '\\' && quote != '\'':
			escape = true
		case quote != 0:
			if r == quote {
				quote = 0
			} else {
				word.WriteRune(r)
			}
		case r == '\'' || r == '"':
			quote = r
		case r == ' ' || r == '\t' || r == '\n':
			if started {
				args = append(args, word.String())
				word.Reset()
				started = false
			}
			continue
		default:
			word.WriteRune(r)
		}
		started = true
	}
	if started {
		args = append(args, word.String())
	}
	if escape || quote != 0 || len(args) == 0 || args[0] == "" {
		return nil, errors.New("EDITOR 格式错误")
	}
	return args, nil
}

func (a *app) edit(reset bool) error {
	old, err := a.readConfig()
	if err != nil {
		return err
	}
	in := bufio.NewReader(os.Stdin)
	var data []byte
	if reset {
		if err = confirm(in, "将备份原配置并恢复默认配置。"); err != nil {
			return err
		}
		data, err = a.defaultJSON()
		if err != nil {
			return err
		}
	} else {
		if a.admin {
			return errors.New("请以目标用户身份编辑配置，保存时会请求 sudo")
		}
		args, err := editorArgs(os.Getenv("EDITOR"))
		if err != nil {
			return err
		}
		dir, err := os.MkdirTemp("", "ramdisk-*")
		if err != nil {
			return err
		}
		defer os.RemoveAll(dir)
		candidate := filepath.Join(dir, "config.json")
		if err = os.WriteFile(candidate, old, 0600); err != nil {
			return err
		}
		for {
			cmd := exec.Command(args[0], append(args[1:], candidate)...)
			cmd.Stdin, cmd.Stdout, cmd.Stderr = os.Stdin, os.Stdout, os.Stderr
			if err = cmd.Run(); err != nil {
				return fmt.Errorf("编辑器退出异常，配置未修改，%w", err)
			}
			info, err := os.Lstat(candidate)
			if err != nil || !info.Mode().IsRegular() {
				return errors.New("临时配置必须是普通文件")
			}
			data, err = os.ReadFile(candidate)
			if err != nil {
				return err
			}
			if _, err = a.parse(data, true); err == nil {
				break
			}
			fmt.Fprintln(os.Stderr, "错误："+err.Error())
			if err = confirm(in, "是否继续编辑？"); err != nil {
				return err
			}
		}
	}
	if bytes.Equal(data, old) {
		fmt.Println("配置未修改")
		return nil
	}
	if a.admin {
		return a.save(digest(old), data)
	}
	return a.elevate(bytes.NewReader(data), "_save", digest(old))
}
