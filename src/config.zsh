# 只将配置当作数据。键名先匹配白名单，再用 plutil 按类型读取。
set_defaults() {
  local primary=apfs name
  if has_tmpfs; then primary=tmpfs; fi
  cfg=(logLevel info tmpfs.mountPoint '~/tmpfs' apfs.volumeName Ramdisk)
  for name in $backends; do
    cfg[$name.enabled]=false
    cfg[$name.autoStart]=true
    cfg[$name.excludeFromSpotlight]=true
    cfg[$name.size]=auto
    cfg[$name.directories]=3
    cfg[$name.0]=Downloads
    cfg[$name.1]=Cache/Chrome
    cfg[$name.2]=Cache/Music
  done
  cfg[$primary.enabled]=true
}

default_config() {
  set_defaults
  cat <<EOF
{
  "tmpfs": {
    "enabled": $cfg[tmpfs.enabled],
    "autoStart": true,
    "size": "auto",
    "mountPoint": "~/tmpfs",
    "excludeFromSpotlight": true,
    "directories": ["Downloads", "Cache/Chrome", "Cache/Music"]
  },
  "apfs": {
    "enabled": $cfg[apfs.enabled],
    "autoStart": true,
    "size": "auto",
    "volumeName": "Ramdisk",
    "excludeFromSpotlight": true,
    "directories": ["Downloads", "Cache/Chrome", "Cache/Music"]
  },
  "logLevel": "info"
}
EOF
}

extract() {
  # 末尾加标记，避免命令替换吞掉字符串结尾的换行符。
  local raw
  raw=$(plutil -extract "$1" raw -expect "$2" -n - <<< "$3" 2>/dev/null && print -rn '.') ||
    { fail "${1#settings.} 类型错误，应为 $2"; return 1; }
  REPLY=${raw%.}
}

read_object() {
  local prefix=$1 doc=$2 key field kind i count
  local -a keys
  extract "settings${prefix:+.$prefix}" dictionary "$doc" || return 1
  keys=("${(@f)REPLY}")
  for key in "$keys[@]"; do
    [[ -n $key ]] || continue
    field=${prefix:+$prefix.}$key
    (( ++key_count ))
    if [[ -z $prefix ]]; then
      case $key in
        tmpfs|apfs) read_object "$key" "$doc" || return 1; continue ;;
        logLevel) kind=string ;;
        *) fail "未知字段 $field"; return 1 ;;
      esac
    else
      case $field in
        *.enabled|*.autoStart|*.excludeFromSpotlight) kind=bool ;;
        *.size|tmpfs.mountPoint|apfs.volumeName) kind=string ;;
        *.directories) kind=array ;;
        *) fail "未知字段 $field"; return 1 ;;
      esac
      [[ $key != *.* ]] || { fail "未知字段 $field"; return 1; }
    fi
    extract "settings.$field" "$kind" "$doc" || return 1
    [[ $REPLY != *[[:cntrl:]]* ]] || { fail "$field 含控制字符"; return 1; }
    cfg[$field]=$REPLY
    if [[ $kind == array ]]; then
      count=$REPLY
      for ((i=0; i<count; i++)); do
        extract "settings.$field.$i" string "$doc" || return 1
        cfg[$prefix.$i]=$REPLY
      done
    fi
  done
  return 0
}

valid_relative() {
  local LC_ALL=C part value=$1
  [[ -n $value && $value != /* && $value != */ && $value != *//* &&
     $value != *[[:cntrl:]:]* ]] || return 1
  for part in "${(@s:/:)value}"; do
    [[ -n ${part//[[:space:]]/} && $part != . && $part != .. && $part != '~' && $#part -le 255 ]] || return 1
  done
}

size_mib() {
  local value=$1 amount
  if [[ $value == auto ]]; then
    if (( memory <= 16 * 1024**3 )); then REPLY=512
    elif (( memory <= 48 * 1024**3 )); then REPLY=1024
    else REPLY=2048
    fi
  else
    [[ $value == [1-9][0-9]#[mMgG] && $#value -le 13 ]] || return 1
    amount=${value%?}
    if [[ $value == *[gG] ]]; then (( amount *= 1024 )); fi
    REPLY=$amount
  fi
}

check_capacity() {
  (( $1 <= limit_mib )) || fail "tmpfs.size 和 apfs.size 合计 $1 MiB，超过物理内存的 50%"
}

validate_backend() {
  local name=$1 sub parent dir i LC_ALL=C
  if [[ $name == tmpfs ]]; then
    parent=$user_home
    sub=$cfg[tmpfs.mountPoint]
    case $sub in
      '~/'*) sub=${sub[3,-1]} ;;
      "$user_home/"*) sub=${sub#"$user_home/"} ;;
      *) fail 'tmpfs.mountPoint 必须位于目标用户家目录下'; return 1 ;;
    esac
    valid_relative "$sub" || { fail 'tmpfs.mountPoint 路径无效'; return 1; }
    if [[ $cfg[tmpfs.enabled] == true ]] && ! has_tmpfs; then
      fail 'tmpfs.enabled 需要系统提供 mount_tmpfs'; return 1
    fi
  else
    parent=$volumes
    sub=$cfg[apfs.volumeName]
    valid_relative "$sub" && [[ $sub != */* && $sub != -* ]] ||
      { fail 'apfs.volumeName 必须是单个卷名'; return 1; }
  fi
  local dest=$parent/$sub
  (( $#dest < 1024 )) || { fail "$name 挂载路径过长"; return 1; }
  if [[ $cfg[$name.enabled] == true && $check_paths == yes ]]; then
    check_path "$parent" "$sub" || return 1
  fi
  cfg[$name.path]=$dest
  for ((i=0; i<cfg[$name.directories]; i++)); do
    dir=$cfg[$name.$i]
    valid_relative "$dir" && (( $#dest + $#dir + 1 < 1024 )) ||
      { fail "$name.directories[$i] 路径无效"; return 1; }
  done
  size_mib "$cfg[$name.size]" || { fail "$name.size 应为 auto 或正整数加 M/G，例如 512M、2G"; return 1; }
  cfg[$name.mib]=$REPLY
}

parse_config() {
  local input=$1 check_paths=${2:-yes} raw json name memory total=0 key_count=0 expected
  set_defaults
  [[ -f $input && ! -L $input ]] || { fail "配置文件无效 $input"; return 1; }
  raw=$(<"$input") || return 1
  [[ ${raw//[[:space:]]/} == \{*\} ]] || { fail '配置必须是 JSON 对象'; return 1; }
  json=$(plutil -convert json -o - - <<< "$raw") || { fail 'JSON 格式错误'; return 1; }
  read_object '' "{\"settings\":$json}" || return 1
  # plutil 会合并重复键，还可能接受 JSON5。替换字符串后检查键数及多余的语法。
  expected=$(LC_ALL=C awk '
    {
      gsub(/"([^"\\]|\\(["\\\/bfnrt]|u[0-9a-fA-F]{4}))*"/, "@")
      gsub(/[ \t\r]/, "")
      text = text $0
    }
    END {
      if (text ~ /,[]}]|[^@]:|["\\\/\047]/) exit 1
      print gsub(/:/, "", text)
    }' <<< "$raw") || { fail '请使用标准 JSON 的双引号和转义，去掉注释和尾逗号'; return 1; }
  [[ $expected == $key_count ]] || { fail '配置含重复字段或非法键名'; return 1; }
  [[ $cfg[logLevel] == (error|warn|info|debug) ]] || { fail 'logLevel 应为 error/warn/info/debug'; return 1; }
  memory=$(sysctl -n hw.memsize) && [[ $memory == [1-9][0-9]# && $#memory -le 18 ]] ||
    { fail '无法确定物理内存'; return 1; }
  limit_mib=$(( memory / 2097152 ))
  for name in $backends; do
    validate_backend "$name" || return 1
    if [[ $cfg[$name.enabled] == true ]]; then (( total += cfg[$name.mib] )); fi
  done
  check_capacity "$total"
}

load_config() {
  protected "$config" && parse_config "$config" "${1:-yes}"
}
