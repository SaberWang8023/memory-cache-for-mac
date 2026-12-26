// Package config 提供两种实现共用的默认配置模板。
package config

import _ "embed"

//go:embed config.example.json
var Example []byte
