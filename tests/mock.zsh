# 仅拼入临时安装副本，正式脚本不读取任何测试环境变量。
[[ -f $root/isolated-test && $EUID != 0 ]] || exit 99
admin() { [[ ${test_admin:-no} == yes ]] }
has_tmpfs() { [[ ! -e $root/no-tmpfs ]] }
dscl() { print -r -- "NFSHomeDirectory: $root/Users/测试 用户" }
chown() { return 0 }
sudo() {
  if [[ $1 == -n ]]; then shift 5; "$@"
  elif [[ -f $root/no-sudo ]]; then print -u2 '禁止提权'; return 1
  else test_admin=yes "$@"
  fi
}
mkdir() {
  if [[ -f $root/no-downloads && ${@[-1]} == */Downloads ]]; then return 1; fi
  /bin/mkdir "$@"
}
sysctl() {
  if [[ $2 == hw.memsize ]]; then print "${test_mem:-17179869184}"
  elif [[ $2 == kern.bootsessionuuid ]]; then print "${test_boot:-boot1}"
  else return 1; fi
}
launchctl() {
  print -r -- "$*" >> "$root/services"
  local scope=${2%%/*}
  case $1 in
    print)
      if [[ $2 == gui/<-> ]]; then [[ ! -f $root/offline ]]; else [[ -f $root/registered-$scope ]]; fi ;;
    bootout) unlink "$root/registered-$scope" ;;
    bootstrap)
      [[ -f $3 && ! -f $root/registered-$scope ]] || return 1
      if [[ -f $root/fail-$scope ]]; then unlink "$root/fail-$scope"; return 1; fi
      : > "$root/registered-$scope" ;;
    *) return 1 ;;
  esac
}
mount() {
  if [[ -f $root/tmpfs ]]; then print -r -- "tmpfs on $(<"$root/tmpfs") (tmpfs, local)"; fi
  if [[ -f $root/apfs ]]; then print -r -- "/dev/disk43s1 on $(<"$root/apfs") (apfs, local)"; fi
  return 0
}
mount_tmpfs() {
  [[ $4 == "$root/Users/"* ]] || return 1
  print -r -- "$4" > "$root/tmpfs"
  print -r -- "$*" >> "$root/creation"
}
simulate_unmount() {
  [[ ! -f $root/busy && $2 == "$root/"* && -f $root/$1 && $2 == "$(<"$root/$1")" ]] || return 1
  mv "$2" "$root/old-$1-$RANDOM" && unlink "$root/$1"
}
umount() { simulate_unmount tmpfs "$1" }
mdutil() { [[ ! -f $root/no-index ]] }
hdiutil() {
  print -r -- "$*" >> "$root/hdi"
  case $1 in
    attach) print '/dev/disk42   ' ;;
    detach)
      [[ $# == 2 && $2 == /dev/disk42 ]] || return 1
      if [[ -f $root/apfs ]]; then simulate_unmount apfs "$(<"$root/apfs")"; fi ;;
    info)
      local image=ram://1048576
      [[ ! -f $root/foreign ]] || image=/other.dmg
      print -r -- "{\"images\":[{\"image-path\":\"$image\",\"system-entities\":[{\"dev-entry\":\"/dev/disk42\"}]}]}" ;;
    *) return 1 ;;
  esac
}
diskutil() {
  case $1 in
    partitionDisk)
      [[ $2 == /dev/disk42 && ! -f $root/no-partition ]] || return 1
      mkdir "$volumes/$5" && print -r -- "$volumes/$5" > "$root/apfs" ;;
    info)
      local uuid=volume1
      [[ ! -e $root/replaced ]] || uuid=volume2
      print -r -- "{\"MountPoint\":\"$3\",\"FilesystemType\":\"apfs\",\"APFSPhysicalStores\":[{\"APFSPhysicalStore\":\"disk42s2\"}],\"VolumeUUID\":\"$uuid\"}" ;;
    *) return 1 ;;
  esac
}
