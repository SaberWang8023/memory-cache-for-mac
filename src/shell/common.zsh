# 安装脚本和管理命令共用的系统环境。
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
export LC_ALL=en_US.UTF-8
setopt EXTENDED_GLOB PIPE_FAIL NO_UNSET
umask 022
zmodload zsh/system || exit 1
zmodload -F zsh/stat b:zstat || exit 1

root=''
base="$root/Library/Application Support/Ramdisk"
config="$base/config.json"
command_file="$root/usr/local/bin/ramdisk"
volumes="$root/Volumes"
label=com.local.ramdisk
typeset -a backends=(tmpfs apfs)
typeset -A cfg levels=(error 0 warn 1 info 2 debug 3)
typeset -A state_file=(tmpfs "$base/tmpfs.state" apfs "$base/user/apfs.state")
typeset -a cleanup_files=()
trap 'for f in "$cleanup_files[@]"; do [[ ! -f $f ]] || /bin/unlink "$f"; done' EXIT
trap 'exit 1' INT TERM HUP

fail() { print -ru2 -- "错误：$*"; return 1 }
log() {
  local level=$1 limit=${cfg[logLevel]:-info}
  shift
  (( levels[$level] <= levels[$limit] )) || return 0
  if [[ $level == error || $level == warn ]]; then
    print -ru2 -- "[$level] $*"
  else
    print -r -- "[$level] $*"
  fi
}

confirm() {
  local answer
  print -ru2 -- "$1 输入 yes 确认，其他输入取消。"
  read -r answer && [[ $answer == yes ]] || fail '操作已取消'
}

admin() { (( EUID == 0 )) }
has_tmpfs() { [[ -x /sbin/mount_tmpfs ]] }
as_user() {
  if admin; then
    sudo -n -H -u "#$target_uid" -- "$@"
  else
    "$@"
  fi
}
on_backend() {
  local name=$1
  shift
  if [[ $name == apfs ]]; then as_user "$@"; else "$@"; fi
}

protected() {
  local -A details
  [[ ! -L $1 ]] && zstat -H details -- "$1" &&
    (( details[uid] == 0 && !(details[mode] & 8#22) )) ||
    fail "必须由 root 持有且组和其他用户不可写 $1"
}

read_owner() {
  local -a owner
  [[ -f $base/owner ]] && protected "$base/owner" || return 1
  owner=("${(@f)$(<"$base/owner")}")
  (( $#owner == 3 )) && [[ $owner[1] == [1-9][0-9]# && $owner[3] == "$root/Users/"* ]] ||
    { fail '安装归属记录无效'; return 1; }
  target_uid=$owner[1]
  target_user=$owner[2]
  user_home=$owner[3]
  [[ $(id -u "$target_user") == "$target_uid" && ${user_home:A} == "$user_home" ]] ||
    { fail '目标账户或家目录已变化'; return 1; }
  local actor=$EUID
  if admin; then actor=${SUDO_UID:-0}; fi
  [[ $actor == 0 || $actor == "$target_uid" ]] || fail '仅允许安装时指定的用户管理内存盘'
}

lock_manager() {
  [[ -f $base/lock && ! -L $base/lock ]] &&
    zsystem flock -f lock_fd -t 30 "$base/lock" || fail '无法取得管理锁，请稍后重试'
}

# 在目标目录创建临时文件，重命名时读者只会看到完整的旧文件或新文件。
atomic_copy() {
  local input=$1 dest=$2 mode=${3:-644} staged
  staged=$(mktemp "${dest:h}/.ramdisk.XXXXXXXX") || return 1
  cleanup_files+=("$staged")
  [[ ! -d $dest && ! -L $dest ]] && cat "$input" > "$staged" &&
    chmod "$mode" "$staged" && mv -f "$staged" "$dest"
}

# 每一层都检查，不允许中途跳转到其他目录。
check_path() {
  local current=$1 part rest=$2 create=${3:-no}
  [[ -d $current && ! -L $current ]] || { fail "根目录不安全 $current"; return 1; }
  for part in "${(@s:/:)rest}"; do
    current+=/$part
    [[ ! -L $current ]] || { fail "拒绝符号链接 $current"; return 1; }
    if [[ -e $current ]]; then
      [[ -d $current ]] || { fail "已有同名文件 $current"; return 1; }
    elif [[ $create == yes ]]; then
      as_user mkdir -m 700 "$current" || return 1
    fi
  done
  return 0
}
