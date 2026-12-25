#!/bin/sh
# 各阶段共用临时安装目录，单独执行时从隔离测试入口开始。
if [ -z "${sandbox:-}" ] || [ ! -f "$sandbox/isolated-test" ]; then
  exec /bin/sh "$(dirname "$0")/run.sh"
fi

# 校验配置格式、容量边界、默认后端和部分字段。
for bad in '{tmpfs:{}}' "{'tmpfs':{}}" '{"tmpfs":{},}' '{"tmpfs":{/*注释*/}}' \
  '{"tmpfs":{"directories":["缓存",]}}'; do
  configure "$bad"
  reject "$cmd" validate
done
configure '{"tmpfs":{"directories":["\u4e2d\u6587","A\"B","a\/b"]}}'
ok "$cmd" validate
configure '{}'
for pair in 16:512 17:1024 48:1024 49:2048; do
  export test_mem=$(( ${pair%:*} * 1024**3 ))
  ok "$cmd" status
  contains "${pair#*:} MiB"
done
unset test_mem
: > "$sandbox/no-tmpfs"
ok "$cmd" status apfs
contains '已启用'
configure '{"tmpfs":{"enabled":true}}'
reject "$cmd" validate
contains mount_tmpfs
unlink "$sandbox/no-tmpfs"
configure '{"tmpfs":{"size":"4G"},"apfs":{"enabled":true,"size":"4096m"}}'
ok "$cmd" validate
configure '{"tmpfs":{"size":"4G"},"apfs":{"enabled":true,"size":"4097m"}}'
reject "$cmd" validate
contains '50%'
for bad in 'null' '[]' '{' '{"tmpfs":false}' '{"logLevel":"trace"}' '{"tmpfs":{"weird":true}}' \
  '{"tmpfs":{"size":"1g","size":"2g"}}' '{"tmpfs":{"size":"1G","s\u0069ze":"2G"}}' \
  '{"apfs":{"enabled":"true"}}' '{"tmpfs":{"autoStart":1}}' '{"tmpfs":{"excludeFromSpotlight":null}}' \
  '{"apfs":{"directories":"abc"}}' '{"apfs":{"directories":[1]}}' '{"tmpfs":{"directories":["a\n"]}}' \
  '{"tmpfs":{"directories":["a\u0000b"]}}' '{"tmpfs":{"size":22}}' '{"unknown":true}' '{"logLevel":false}'; do
  configure "$bad"
  reject "$cmd" validate
done
for bad in 0m 08G 1.5G 1T 1 8589934592G 999999999999999999999M; do
  configure "{\"tmpfs\":{\"size\":\"$bad\"}}"
  reject "$cmd" validate
done
for bad in '/' '/etc' '..' '.' 'a/../b' 'a//b' 'a/' 'a:b' '' '   '; do
  configure "{\"tmpfs\":{\"directories\":[\"$bad\"]}}"
  reject "$cmd" validate
done
for bad in '-force' '/' '.' '..' 'a/b' '' 'a:b'; do
  configure "{\"apfs\":{\"volumeName\":\"$bad\"}}"
  reject "$cmd" validate
done
for bad in '~' '~/' '~/../tmp' '/Users/other' '/tmp' '~//etc'; do
  configure "{\"tmpfs\":{\"mountPoint\":\"$bad\"}}"
  reject "$cmd" validate
done
configure '{}'
chmod 666 "$config"
reject "$cmd" validate
chmod 644 "$config"
reject "$cmd" start --yes
reject "$cmd" restart --yes --yes
reject "$cmd" status fake
reject "$cmd" config --yes
reject "$cmd" reset

# 编辑器先给出非法配置，第二次才写入正确内容。
cat > "$sandbox/editor" <<'EDITOR'
#!/bin/sh
if grep -q typo "$1"; then
  echo '{"tmpfs":{"size":"3G"}}' > "$1"
else
  echo '{"typo":true}' > "$1"
fi
EDITOR
chmod +x "$sandbox/editor"
export EDITOR=editor
export PATH="$sandbox:$PATH"
reject "$cmd" config <<< no
contains '{}' "$config"
ok "$cmd" config <<< yes
contains '3G' "$config"
contains '{}' "$config.bak"
test_admin_save_wrong_digest() { test_admin=yes "$cmd" _save stale <<< "{}"; }
reject test_admin_save_wrong_digest
configure '{'
reject "$cmd" config --reset <<< no
ok "$cmd" config --reset <<< yes
contains '{' "$config.invalid"
contains '{}' "$config.bak"
ok cmp "$sandbox/default.json" "$config"
unset EDITOR
export PATH=${PATH#*:}
