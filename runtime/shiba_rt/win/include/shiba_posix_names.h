// Every POSIX name the Windows runtime defines (win/*.c), renamed into the
// runtime's own namespace: force-included first into each runtime source
// (crates/shiba_link/build.rs), so the code keeps its POSIX spelling. Without
// it the runtime's `stat`, `open`, `pthread_create`, … are global symbols of
// every program, and a C library linked beside it that defines or inlines
// the same name (OpenSSL's static libcrypto carries UCRT's inline `stat`)
// fails the link with a duplicate symbol.
//
// Regenerate the list from what the archive defines:
//   llvm-nm -g --defined-only libshiba_rt.a | grep " T " (minus shiba_*, main
//   and UCRT's own inline stdio functions).
#ifndef SHIBA_POSIX_NAMES_H
#define SHIBA_POSIX_NAMES_H

#define access shiba_px_access
#define chdir shiba_px_chdir
#define chmod shiba_px_chmod
#define clock_getres shiba_px_clock_getres
#define clock_gettime shiba_px_clock_gettime
#define close shiba_px_close
#define closedir shiba_px_closedir
#define dup shiba_px_dup
#define dup2 shiba_px_dup2
#define execv shiba_px_execv
#define execve shiba_px_execve
#define execvp shiba_px_execvp
#define fchmod shiba_px_fchmod
#define fcntl shiba_px_fcntl
#define fdatasync shiba_px_fdatasync
#define flock shiba_px_flock
#define fork shiba_px_fork
#define fstat shiba_px_fstat
#define fsync shiba_px_fsync
#define ftruncate shiba_px_ftruncate
#define futimens shiba_px_futimens
#define getcwd shiba_px_getcwd
#define getegid shiba_px_getegid
#define getentropy shiba_px_getentropy
#define geteuid shiba_px_geteuid
#define getgid shiba_px_getgid
#define getgrgid_r shiba_px_getgrgid_r
#define getgrnam_r shiba_px_getgrnam_r
#define gethostname shiba_px_gethostname
#define getpagesize shiba_px_getpagesize
#define getpgid shiba_px_getpgid
#define getpid shiba_px_getpid
#define getppid shiba_px_getppid
#define getpwnam_r shiba_px_getpwnam_r
#define getpwuid_r shiba_px_getpwuid_r
#define getrandom shiba_px_getrandom
#define getrlimit shiba_px_getrlimit
#define getuid shiba_px_getuid
#define gmtime_r shiba_px_gmtime_r
#define ioctl shiba_px_ioctl
#define isatty shiba_px_isatty
#define kill shiba_px_kill
#define link shiba_px_link
#define localtime_r shiba_px_localtime_r
#define lseek shiba_px_lseek
#define lstat shiba_px_lstat
#define madvise shiba_px_madvise
#define mkdir shiba_px_mkdir
#define mmap shiba_px_mmap
#define mprotect shiba_px_mprotect
#define munmap shiba_px_munmap
#define nanosleep shiba_px_nanosleep
#define open shiba_px_open
#define opendir shiba_px_opendir
#define pipe shiba_px_pipe
#define poll shiba_px_poll
#define posix_memalign shiba_px_posix_memalign
#define posix_spawn shiba_px_posix_spawn
#define posix_spawnp shiba_px_posix_spawnp
#define pread shiba_px_pread
#define pthread_attr_destroy shiba_px_pthread_attr_destroy
#define pthread_attr_getstacksize shiba_px_pthread_attr_getstacksize
#define pthread_attr_init shiba_px_pthread_attr_init
#define pthread_attr_setstacksize shiba_px_pthread_attr_setstacksize
#define pthread_cond_broadcast shiba_px_pthread_cond_broadcast
#define pthread_cond_destroy shiba_px_pthread_cond_destroy
#define pthread_cond_init shiba_px_pthread_cond_init
#define pthread_cond_signal shiba_px_pthread_cond_signal
#define pthread_cond_timedwait shiba_px_pthread_cond_timedwait
#define pthread_cond_wait shiba_px_pthread_cond_wait
#define pthread_condattr_destroy shiba_px_pthread_condattr_destroy
#define pthread_condattr_init shiba_px_pthread_condattr_init
#define pthread_condattr_setclock shiba_px_pthread_condattr_setclock
#define pthread_create shiba_px_pthread_create
#define pthread_detach shiba_px_pthread_detach
#define pthread_equal shiba_px_pthread_equal
#define pthread_getspecific shiba_px_pthread_getspecific
#define pthread_join shiba_px_pthread_join
#define pthread_key_create shiba_px_pthread_key_create
#define pthread_mutex_destroy shiba_px_pthread_mutex_destroy
#define pthread_mutex_init shiba_px_pthread_mutex_init
#define pthread_mutex_lock shiba_px_pthread_mutex_lock
#define pthread_mutex_trylock shiba_px_pthread_mutex_trylock
#define pthread_mutex_unlock shiba_px_pthread_mutex_unlock
#define pthread_once shiba_px_pthread_once
#define pthread_rwlock_destroy shiba_px_pthread_rwlock_destroy
#define pthread_rwlock_init shiba_px_pthread_rwlock_init
#define pthread_rwlock_rdlock shiba_px_pthread_rwlock_rdlock
#define pthread_rwlock_tryrdlock shiba_px_pthread_rwlock_tryrdlock
#define pthread_rwlock_trywrlock shiba_px_pthread_rwlock_trywrlock
#define pthread_rwlock_unlock shiba_px_pthread_rwlock_unlock
#define pthread_rwlock_wrlock shiba_px_pthread_rwlock_wrlock
#define pthread_self shiba_px_pthread_self
#define pthread_setspecific shiba_px_pthread_setspecific
#define pthread_sigmask shiba_px_pthread_sigmask
#define pwrite shiba_px_pwrite
#define read shiba_px_read
#define readdir shiba_px_readdir
#define readlink shiba_px_readlink
#define realpath shiba_px_realpath
#define rewinddir shiba_px_rewinddir
#define rmdir shiba_px_rmdir
#define sched_yield shiba_px_sched_yield
#define setenv shiba_px_setenv
#define setpgid shiba_px_setpgid
#define setrlimit shiba_px_setrlimit
#define setsid shiba_px_setsid
#define sigaction shiba_px_sigaction
#define sigaddset shiba_px_sigaddset
#define sigdelset shiba_px_sigdelset
#define sigemptyset shiba_px_sigemptyset
#define sigfillset shiba_px_sigfillset
#define sigismember shiba_px_sigismember
#define sleep shiba_px_sleep
#define stat shiba_px_stat
#define statvfs shiba_px_statvfs
#define symlink shiba_px_symlink
#define sysconf shiba_px_sysconf
#define tcgetattr shiba_px_tcgetattr
#define tcsetattr shiba_px_tcsetattr
#define umask shiba_px_umask
#define unsetenv shiba_px_unsetenv
#define usleep shiba_px_usleep
#define utimensat shiba_px_utimensat
#define waitpid shiba_px_waitpid
#define write shiba_px_write

#endif
