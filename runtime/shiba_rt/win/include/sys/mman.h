// POSIX <sys/mman.h> on Win32: file mappings and anonymous memory on
// MapViewOfFile and VirtualAlloc (win/fs.c). Only what the runtime asks for.
#ifndef SHIBA_WIN_SYS_MMAN_H
#define SHIBA_WIN_SYS_MMAN_H

#include "shiba_win.h"

#define PROT_NONE 0
#define PROT_READ 1
#define PROT_WRITE 2
#define PROT_EXEC 4
#define MAP_SHARED 1
#define MAP_PRIVATE 2
#define MAP_FIXED 0x10
#define MAP_ANON 0x20
#define MAP_ANONYMOUS MAP_ANON
#define MAP_NORESERVE 0x4000
#define MAP_FAILED ((void *)-1)
#define MADV_DONTNEED 4

void *mmap(void *addr, size_t len, int prot, int flags, int fd, off_t offset);
int munmap(void *addr, size_t len);
int mprotect(void *addr, size_t len, int prot);
int madvise(void *addr, size_t len, int advice);

#endif
