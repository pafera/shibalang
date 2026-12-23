// The POSIX calls of <unistd.h> on Win32 (docs/windows.md). Descriptors
// are UCRT descriptors; paths are UTF-8. Implemented in win/fd.c, win/fs.c and
// win/sys.c.
#ifndef SHIBA_WIN_UNISTD_H
#define SHIBA_WIN_UNISTD_H

#include <stdio.h>
#include <stddef.h>

#include "shiba_win.h"

#define STDIN_FILENO 0
#define STDOUT_FILENO 1
#define STDERR_FILENO 2

#ifndef SEEK_SET
#define SEEK_SET 0
#define SEEK_CUR 1
#define SEEK_END 2
#endif

#define F_OK 0
#define X_OK 1
#define W_OK 2
#define R_OK 4

#define _SC_PAGESIZE 30
#define _SC_NPROCESSORS_CONF 83
#define _SC_NPROCESSORS_ONLINE 84
#define _SC_NPROCESSORS_ONLN _SC_NPROCESSORS_ONLINE
#define _SC_OPEN_MAX 4
#define _SC_CLK_TCK 2

// `stdio`'s file lock, as POSIX names it.
#define flockfile(file) _lock_file(file)
#define funlockfile(file) _unlock_file(file)

ssize_t read(int fd, void *buffer, size_t len);
ssize_t write(int fd, const void *buffer, size_t len);
ssize_t pread(int fd, void *buffer, size_t len, off_t offset);
ssize_t pwrite(int fd, const void *buffer, size_t len, off_t offset);
off_t lseek(int fd, off_t offset, int whence);
int close(int fd);
int dup(int fd);
int dup2(int from, int to);
int pipe(int fds[2]);
int ftruncate(int fd, off_t len);
int fsync(int fd);
int fdatasync(int fd);
int isatty(int fd);

// UCRT declares `unlink` and `rename` (stdio.h, dllimport, and its `rename`
// refuses to replace a file), so ours go by other names behind macros.
int shiba_win_unlink(const char *path);
#define unlink shiba_win_unlink
int shiba_win_rename(const char *from, const char *to);
#define rename shiba_win_rename
int rmdir(const char *path);
int access(const char *path, int mode);
int chdir(const char *path);
char *getcwd(char *buffer, size_t cap);
int symlink(const char *target, const char *path);
ssize_t readlink(const char *path, char *buffer, size_t cap);
int link(const char *from, const char *to);

pid_t getpid(void);
pid_t getppid(void);
uid_t getuid(void);
uid_t geteuid(void);
gid_t getgid(void);
gid_t getegid(void);
// `len` is an `int`, as in Winsock's declaration of the same name.
int gethostname(char *name, int len);
long sysconf(int name);
int getpagesize(void);
int getentropy(void *buffer, size_t len);

unsigned int sleep(unsigned int seconds);
int usleep(useconds_t micros);

// Process creation is a later stage: these fail with ENOSYS.
pid_t fork(void);
pid_t setsid(void);
int setpgid(pid_t pid, pid_t group);
pid_t getpgid(pid_t pid);
int execve(const char *path, char *const argv[], char *const envp[]);
int execv(const char *path, char *const argv[]);
int execvp(const char *file, char *const argv[]);

#endif
