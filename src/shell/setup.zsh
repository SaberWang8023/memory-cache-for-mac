#!/bin/zsh -f
lib=${0:A:h}
template="$lib/../../config/config.example.json"
source "$lib/common.zsh" || exit 1
source "$lib/config.zsh" || exit 1
source "$lib/disks.zsh" || exit 1
typeset -a programs=(common.zsh config.zsh disks.zsh ramdisk)
typeset -A domain plist logs

setup_user() {
  admin && [[ -n ${SUDO_USER:-} && ${SUDO_UID:-} == [1-9][0-9]# ]] ||
    { fail '请由目标用户通过 sudo 执行'; return 1; }
  target_user=$SUDO_USER
  target_uid=$SUDO_UID
  [[ $(id -u "$target_user") == "$target_uid" ]] || return 1
  local info
  info=$(dscl . -read "/Users/$target_user" NFSHomeDirectory) || return 1
  user_home=${info#NFSHomeDirectory: }
  [[ $user_home == "$root/Users/"* && -d $user_home && ${user_home:A} == "$user_home" &&
     $user_home != *[[:cntrl:]]* ]] || fail '目标用户家目录无效'
}

paths_for_services() {
  domain=(tmpfs system apfs "gui/$target_uid")
  plist=(tmpfs "$root/Library/LaunchDaemons/$label.plist" apfs "$user_home/Library/LaunchAgents/$label.plist")
  logs=(tmpfs "$root/Library/Logs" apfs "$user_home/Library/Logs")
}

write_service() {
  local name=$1 file dest=$plist[$1]
  file=$(mktemp "$base/.service.XXXXXXXX") || return 1
  cleanup_files+=("$file")
  plutil -create xml1 "$file" &&
    plutil -insert Label -string "$label" "$file" &&
    plutil -insert ProgramArguments -array "$file" &&
    plutil -insert ProgramArguments.0 -string "$base/ramdisk" "$file" &&
    plutil -insert ProgramArguments.1 -string _auto "$file" &&
    plutil -insert ProgramArguments.2 -string "$name" "$file" &&
    plutil -insert RunAtLoad -bool YES "$file" &&
    plutil -insert StandardOutPath -string "$logs[$name]/memory-cache.log" "$file" &&
    plutil -insert StandardErrorPath -string "$logs[$name]/memory-cache.err.log" "$file" &&
    chmod 644 "$file" &&
    on_backend "$name" mkdir -p "${dest:h}" "$logs[$name]" &&
    on_backend "$name" install -m 644 "$file" "$dest"
}

register_service() {
  local name=$1 scope=$domain[$1]
  # 没有图形会话时，LaunchAgent 将在用户登录时自动加载。
  if [[ $name == apfs ]] && ! launchctl print "$scope" >/dev/null 2>&1; then return 0; fi
  if launchctl print "$scope/$label" >/dev/null 2>&1; then
    launchctl bootout "$scope/$label" || return 1
  fi
  if [[ $2 == install ]]; then launchctl bootstrap "$scope" "$plist[$name]"; fi
}

check_command() {
  if [[ -e $command_file || -L $command_file ]]; then
    [[ -L $command_file && $(readlink "$command_file") == "$base/ramdisk" ]] ||
      fail "已有其他命令，拒绝覆盖 $command_file"
  fi
}

install_app() {
  local file name mode tmp
  mkdir -p "$base" && protected "$base" || return 1
  if [[ ! -e $base/owner ]]; then
    [[ -z $(ls -A "$base") ]] || { fail '安装归属不明，拒绝接管'; return 1; }
    (setopt NO_CLOBBER; print -rl -- "$target_uid" "$target_user" "$user_home" > "$base/owner") || return 1
  fi
  read_owner || return 1
  if [[ ! -e $base/lock ]]; then
    (setopt NO_CLOBBER; : > "$base/lock") || return 1
  fi
  [[ -f $base/lock && ! -L $base/lock ]] && chown "$target_uid" "$base/lock" &&
    chmod 600 "$base/lock" && lock_manager || return 1
  if [[ ! -e $config ]]; then
    tmp=$(mktemp "$base/.default.XXXXXXXX") || return 1
    cleanup_files+=("$tmp")
    default_config > "$tmp" && atomic_copy "$tmp" "$config" || return 1
  fi
  load_config || return 1
  mkdir -p "$base/user" "${command_file:h}" && [[ ! -L $base/user ]] &&
    chown "$target_uid" "$base/user" || return 1
  atomic_copy "$template" "$base/config.example.json" || return 1
  for file in $programs; do
    mode=644
    [[ $file != ramdisk ]] || mode=755
    atomic_copy "$lib/$file" "$base/$file" "$mode" || return 1
  done
  if [[ ! -L $command_file ]]; then ln -s "$base/ramdisk" "$command_file" || return 1; fi
  for name in $backends; do write_service "$name" || return 1; done
  for name in $backends; do register_service "$name" install || return 1; done
  print -r -- "已安装 Shell 版，目标用户 $target_user，配置文件 $config"
  print '自动启动由 launchd 执行，运行 ramdisk status 查看挂载结果。'
}

remove_file() {
  local name=$1 file=$2
  if [[ -e $file || -L $file ]]; then on_backend "$name" unlink "$file"; fi
}

uninstall_app() {
  local name file
  protected "$base" && read_owner || return 1
  if [[ -e $base/lock ]]; then lock_manager || return 1; fi
  read_boot || return 1
  for name in $backends; do
    read_state "$name" || { fail "无法核实 $name 运行状态"; return 1; }
    [[ -z $live[$name] ]] || { fail "$name 正在运行，请先执行 ramdisk stop"; return 1; }
  done
  for name in $backends; do register_service "$name" uninstall || return 1; done
  for name in $backends; do
    for file in "$plist[$name]" "$state_file[$name]" "$logs[$name]"/memory-cache{,.err}.log; do
      remove_file "$name" "$file" || return 1
    done
  done
  remove_file tmpfs "$command_file" || return 1
  for file in $programs config.example.json lock; do remove_file tmpfs "$base/$file" || return 1; done
  rmdir "$base/user" 2>/dev/null || true
  if [[ $1 == --purge ]]; then
    for file in "$config" "$config.bak" "$config.invalid" "$base/owner"; do
      remove_file tmpfs "$file" || return 1
    done
    rmdir "$base" 2>/dev/null || true
    print '已卸载并清除配置与备份'
  else
    print -r -- "已卸载，配置保留在 $config"
  fi
}

setup_main() {
  local usage='用法：sudo ./install.sh shell 或 sudo ./uninstall.sh [--purge]'
  if [[ $# == 2 && $2 == (--help|-h) ]]; then print "$usage"; return 0; fi
  [[ ($# == 1 && $1 == (install|uninstall)) || ($# == 2 && $1 == uninstall && $2 == --purge) ]] ||
    { fail "$usage"; return 1; }
  setup_user && check_command || return 1
  paths_for_services
  if [[ $1 == install ]]; then install_app; else uninstall_app "${2:-}"; fi
}

setup_main "$@"
