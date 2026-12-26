# 配置描述下一次创建的盘。运行记录只描述已经核实的挂载。
typeset -A live actual device identity record pending
boot_id=''

read_boot() {
  boot_id=$(sysctl -n kern.bootsessionuuid) && [[ -n $boot_id ]] ||
    fail '无法获取当前启动会话'
}

# 无法取得挂载表时拒绝继续，不能当作空表。
probe_mount() {
  local dest=$1 table line
  local -A here parent
  mounted=no
  table=$(mount) || return 1
  for line in "${(@f)table}"; do
    if [[ $line == *" on $dest ("* ]]; then
      mounted=yes
      [[ $line != "tmpfs on $dest (tmpfs"[,\)]* ]] || mounted=tmpfs
      return 0
    fi
  done
  if [[ -d $dest ]]; then
    zstat -H here -- "$dest" && zstat -H parent -- "${dest:h}" || return 1
    if [[ $here[device] != $parent[device] ]]; then mounted=yes; fi
  fi
  return 0
}

available() {
  local dest=$1 mounted
  local -a contents
  probe_mount "$dest" || return 1
  [[ $mounted == no ]] || { fail "挂载点已被占用 $dest"; return 1; }
  if [[ -d $dest ]]; then
    [[ -r $dest && -x $dest ]] || { fail "无法检查挂载目录 $dest"; return 1; }
    contents=("$dest"/*(ND[1]))
    (( ! $#contents )) ||
      { fail "拒绝覆盖非空目录 $dest"; return 1; }
  fi
  return 0
}

# APFS 卷和底层 RAM 设备的编号通常不同，必须核对物理存储及卷 UUID。
disk_identity() {
  local name=$1 dest=$2 disk=$3 info mounted
  if [[ $name == tmpfs ]]; then
    probe_mount "$dest" && [[ $mounted == tmpfs ]] || return 1
    REPLY=$(stat -f '%d:%.9FB:%i' "$dest") || return 1
  else
    [[ $disk == /dev/disk[0-9]## ]] || return 1
    info=$(as_user diskutil info -plist "$dest") || return 1
    extract MountPoint string "$info" && [[ $REPLY == "$dest" ]] &&
      extract FilesystemType string "$info" && [[ $REPLY == apfs ]] &&
      extract APFSPhysicalStores array "$info" && [[ $REPLY == 1 ]] &&
      extract APFSPhysicalStores.0.APFSPhysicalStore string "$info" &&
      [[ $REPLY == "${disk:t}s"[0-9]## ]] &&
      extract VolumeUUID string "$info" || return 1
  fi
  [[ -n $REPLY && $REPLY != *[[:cntrl:]]* ]]
}

verify_image() {
  local disk=$1 info i j images entries
  info=$(as_user hdiutil info -plist) && extract images array "$info" || return 1
  images=$REPLY
  for ((i=0; i<images; i++)); do
    extract "images.$i.image-path" string "$info" && [[ $REPLY == ram://* ]] || continue
    extract "images.$i.system-entities" array "$info" || continue
    entries=$REPLY
    for ((j=0; j<entries; j++)); do
      extract "images.$i.system-entities.$j.dev-entry" string "$info" && [[ $REPLY == "$disk" ]] && return 0
    done
  done
  fail "无法确认 $disk 是 RAM 映像，拒绝分离"
}

read_state() {
  local name=$1 file=$state_file[$1] fd data dest disk mib token mounted parent sub
  local -a fields
  live[$name]=''
  actual[$name]=0
  record[$name]=''
  pending[$name]=no
  [[ -e $file || -L $file ]] || return 0
  [[ -f $file && ! -L $file ]] && sysopen -r -o nofollow,nonblock -u fd "$file" || return 1
  data=$(head -c 16385 <&$fd)
  exec {fd}<&-
  fields=("${(@f)data}")
  [[ $#fields == 5 || ( $#fields == 6 && $fields[6] == pending ) ]] ||
    { fail "$name 运行记录损坏"; return 1; }
  [[ $fields[1] == "$boot_id" ]] || return 0
  dest=$fields[2] disk=$fields[3] mib=$fields[4] token=$fields[5]
  [[ $mib == [1-9][0-9]# && $#mib -le 15 ]] || return 1
  if [[ $name == tmpfs ]]; then
    parent=$user_home
    [[ $disk == - ]] || return 1
  else
    parent=$volumes
    [[ $disk == /dev/disk[0-9]## && ${dest:h} == "$volumes" ]] || return 1
  fi
  sub=${dest#"$parent/"}
  [[ $dest == "$parent/"* ]] && valid_relative "$sub" && check_path "$parent" "$sub" || return 1
  probe_mount "$dest" || return 1
  if [[ $mounted == no ]]; then
    if [[ $name == apfs && -e $disk ]]; then
      fail "卷已离线，请先核对设备 $disk 或重启系统"; return 1
    fi
    return 0
  fi
  disk_identity "$name" "$dest" "$disk" && [[ $REPLY == "$token" ]] ||
    { fail "挂载身份已变化，拒绝操作 $dest"; return 1; }
  live[$name]=$dest
  actual[$name]=$mib
  device[$name]=$disk
  identity[$name]=$token
  record[$name]=$data
  if (( $#fields == 6 )); then pending[$name]=yes; fi
  return 0
}

write_state() {
  local name=$1 disk=$2 token=$3 file=$state_file[$1] staged
  staged=$(on_backend "$name" mktemp "${file:h}/.state.XXXXXXXX") || return 1
  # APFS 状态文件始终由目标用户写入，root 不在用户可写目录中重定向输出。
  # 已完成的盘沿用五行记录，只有初始化期间追加第六行。
  if print -rl -- "$boot_id" "$cfg[$name.path]" "$disk" "$cfg[$name.mib]" "$token" "${@:4}" |
       on_backend "$name" tee "$staged" >/dev/null &&
       on_backend "$name" chmod 644 "$staged" &&
       on_backend "$name" mv -f "$staged" "$file"; then
    return 0
  fi
  on_backend "$name" unlink "$staged"
  return 1
}

prepare_disk() {
  local name=$1 dest=$cfg[$1.path] i
  if [[ $name == tmpfs ]]; then
    # 固定当前目录后再核对设备，避免对替换后的路径执行特权操作。
    (cd -P -- "$dest" && [[ $(stat -f '%d:%.9FB:%i' .) == "$identity[tmpfs]" ]] &&
      chmod 700 . && chown "$target_uid" .) || return 1
  fi
  for ((i=0; i<cfg[$name.directories]; i++)); do
    check_path "$dest" "$cfg[$name.$i]" yes || return 1
  done
  if [[ $cfg[$name.excludeFromSpotlight] == true ]]; then
    as_user /bin/zsh -fc 'setopt NO_CLOBBER; : > "$1/.metadata_never_index"' _ "$dest" 2>/dev/null ||
      log warn "$name 未能创建索引标记"
    disk_identity "$name" "$dest" "$device[$name]" && [[ $REPLY == "$identity[$name]" ]] || return 1
    on_backend "$name" mdutil -i off "$dest" >/dev/null 2>&1 ||
      log warn "$name 未能关闭 Spotlight 索引"
  fi
  return 0
}

start_disk() {
  local name=$1 dest=$cfg[$1.path] mib=$cfg[$1.mib] disk=- output token=''
  log debug "$name 准备创建 $mib MiB，目录数 $cfg[$name.directories]"
  if [[ $name == tmpfs ]]; then
    check_path "$user_home" "${dest#"$user_home/"}" yes && available "$dest" || return 1
    mount_tmpfs -i -s "${mib}m" "$dest" || return 1
  else
    check_path "$volumes" "$cfg[apfs.volumeName]" && available "$dest" || return 1
    if [[ -d $dest ]]; then as_user rmdir "$dest" || return 1; fi
    output=$(as_user hdiutil attach -nomount "ram://$(( mib * 2048 ))") || return 1
    disk=${output%%[[:space:]]*}
    [[ $disk == /dev/disk[0-9]## ]] || { fail '未取得 RAM 设备标识'; return 1; }
    if ! as_user diskutil partitionDisk "$disk" GPT APFS "$cfg[apfs.volumeName]" 0 >/dev/null; then
      as_user hdiutil detach "$disk"; return 1
    fi
  fi
  if disk_identity "$name" "$dest" "$disk"; then token=$REPLY; fi
  if [[ -z $token ]] || ! write_state "$name" "$disk" "$token" pending; then
    if [[ $name == apfs ]]; then
      as_user hdiutil detach "$disk"
    elif [[ -n $token ]] && disk_identity tmpfs "$dest" - && [[ $REPLY == "$token" ]]; then
      umount "$dest"
    fi
    fail "$name 无法确认或记录挂载，请检查 $dest"; return 1
  fi
  finish_disk "$name" "$disk" "$token"
}

finish_disk() {
  local name=$1 dest=$cfg[$1.path] mib=$cfg[$1.mib]
  read_state "$name" && [[ $pending[$name] == yes && $device[$name] == "$2" && $identity[$name] == "$3" ]] ||
    { fail "无法核实内存盘 $dest"; return 1; }
  if [[ $live[$name] != "$dest" || $actual[$name] != "$mib" ]]; then
    fail '初始化未完成，路径或容量已变化，请恢复原配置或使用 restart'; return 1
  fi
  prepare_disk "$name" && write_state "$name" "$2" "$3" || return 1
  log info "$name 已启动 $mib MiB $dest"
}

stop_disk() {
  local name=$1 previous=$record[$1] dest=$live[$1]
  read_state "$name" && [[ -n $previous && $previous == "$record[$name]" ]] ||
    { fail "$name 状态已变化，取消卸载"; return 1; }
  if [[ $name == apfs ]]; then
    verify_image "$device[apfs]" && as_user hdiutil detach "$device[apfs]" || return 1
  else
    umount "$dest" || return 1
  fi
  on_backend "$name" unlink "$state_file[$name]" || return 1
  live[$name]=''
  actual[$name]=0
  log info "$name 已停止 $dest"
}
