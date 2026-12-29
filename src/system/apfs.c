// 使用 macOS SDK 声明的结构和函数类型，兼容两种 CPU 架构。
#include <IOKit/IOKitLib.h>
#include <dlfcn.h>
#include <stdbool.h>
#include <string.h>
#include <sys/attr.h>
#include <sys/mount.h>
#include <uuid/uuid.h>

// Rust 调用方使用相同大小的两个缓冲区。
_Static_assert(sizeof(uuid_string_t) == 37 && sizeof(io_name_t) == 128, "缓冲区大小已改变");

// 仅在检查 APFS 时加载系统框架，避免其他命令承担框架初始化开销。
#define LOAD(name)                                                             \
    __typeof__(&name) query_##name = dlsym(framework, #name);                   \
    if (!query_##name) {                                                       \
        dlclose(framework);                                                    \
        return false;                                                          \
    }

// 只接受完整的以零结尾的字符串，拒绝截断值和嵌入零字节的属性。
static bool property(__typeof__(&IORegistryEntryGetProperty) get,
                     io_object_t entry, const char *key, io_name_t out) {
    io_struct_inband_t value = {0};
    uint32_t size = sizeof(value);
    if (get(entry, key, value, &size) != KERN_SUCCESS ||
        size < 2 || size > sizeof(io_name_t) ||
        strnlen(value, size) != size - 1)
        return false;
    memcpy(out, value, size);
    return true;
}

// 从同一个已打开目录取得文件系统、挂载点、设备和卷 UUID。
// 核验失败或遇到未知的设备拓扑时，调用方仍使用 diskutil。
bool ramdisk_apfs_volume(int fd, const char *path, uuid_string_t uuid,
                         io_name_t store) {
    struct statfs fs;
    struct attrlist attrs = {.bitmapcount = ATTR_BIT_MAP_COUNT,
                             .volattr = ATTR_VOL_INFO | ATTR_VOL_UUID};
    struct { uint32_t length; uuid_t bytes; } result = {0};
    if (fstatfs(fd, &fs) != 0 || strcmp(fs.f_fstypename, "apfs") ||
        strcmp(fs.f_mntonname, path) || strncmp(fs.f_mntfromname, "/dev/disk", 9) ||
        fgetattrlist(fd, &attrs, &result, sizeof(result), 0) != 0 ||
        result.length != sizeof(result) || uuid_is_null(result.bytes))
        return false;
    uuid_unparse_upper(result.bytes, uuid);

    void *framework = dlopen("/System/Library/Frameworks/IOKit.framework/IOKit",
                             RTLD_LAZY | RTLD_LOCAL | RTLD_FIRST);
    if (!framework)
        return false;
    LOAD(IOBSDNameMatching)
    LOAD(IOServiceGetMatchingService)
    LOAD(IOObjectRelease)
    LOAD(IOObjectGetClass)
    LOAD(IORegistryEntryGetProperty)
    LOAD(IORegistryEntryGetParentIterator)
    LOAD(IOIteratorNext)
    LOAD(IOIteratorIsValid)

    bool ok = false;
    io_object_t entry = IO_OBJECT_NULL;
    CFDictionaryRef match = query_IOBSDNameMatching(MACH_PORT_NULL, 0,
                                                    fs.f_mntfromname + 5);
    if (!match)
        goto done;
    // IOServiceGetMatchingService 接管匹配字典。
    entry = query_IOServiceGetMatchingService(MACH_PORT_NULL, match);
    io_name_t registry_uuid, registry_name;
    if (!entry || !property(query_IORegistryEntryGetProperty, entry, "UUID", registry_uuid) ||
        strcmp(registry_uuid, uuid) ||
        !property(query_IORegistryEntryGetProperty, entry, "BSD Name", registry_name) ||
        strcmp(registry_name, fs.f_mntfromname + 5))
        goto done;

    // 只接受从卷到 GPT 整盘每一级都恰好有一个父节点的布局。
    const char *classes[] = {"AppleAPFSVolume", "AppleAPFSContainer",
                             "AppleAPFSMedia", "AppleAPFSContainerScheme",
                             "IOMedia", "IOGUIDPartitionScheme"};
    io_name_t name = {0};
    for (size_t i = 0; i < sizeof(classes) / sizeof(classes[0]); ++i) {
        io_iterator_t parents;
        if (query_IOObjectGetClass(entry, name) != KERN_SUCCESS ||
            strcmp(name, classes[i]))
            goto done;
        if (!strcmp(name, "IOMedia") &&
            !property(query_IORegistryEntryGetProperty, entry, "BSD Name", store))
            goto done;
        if (query_IORegistryEntryGetParentIterator(entry, kIOServicePlane,
                                                   &parents) != KERN_SUCCESS)
            goto done;
        query_IOObjectRelease(entry);
        entry = query_IOIteratorNext(parents);
        io_object_t extra = query_IOIteratorNext(parents);
        bool unique = entry && !extra && query_IOIteratorIsValid(parents);
        if (extra)
            query_IOObjectRelease(extra);
        query_IOObjectRelease(parents);
        if (!unique)
            goto done;
    }
    io_name_t whole;
    ok = query_IOObjectGetClass(entry, name) == KERN_SUCCESS &&
         !strcmp(name, "IOMedia") &&
         property(query_IORegistryEntryGetProperty, entry, "BSD Name", whole) &&
         !strncmp(store, whole, strlen(whole)) && store[strlen(whole)] == 's';
done:
    if (entry)
        query_IOObjectRelease(entry);
    dlclose(framework);
    return ok;
}
