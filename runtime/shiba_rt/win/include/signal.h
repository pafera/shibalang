// UCRT's <signal.h> plus the POSIX signal API as stubs (docs/windows.md):
// the signals UCRT has (SIGINT, SIGTERM, SIGABRT, SIGSEGV...) keep working
// through `signal`; `sigaction` and `kill` fail with ENOSYS.
#ifndef SHIBA_WIN_SIGNAL_H
#define SHIBA_WIN_SIGNAL_H

#include_next <signal.h>

#include "shiba_win.h"

#define SIGHUP 1
#define SIGQUIT 3
#define SIGBUS 7
#define SIGKILL 9
#define SIGUSR1 10
#define SIGUSR2 12
#define SIGPIPE 13
#define SIGALRM 14
#define SIGCHLD 17
#define SIGCONT 18
#define SIGSTOP 19
#define SIGWINCH 28

#define SA_RESTART 0x10000000
#define SA_SIGINFO 4
#define SA_NOCLDSTOP 1
#define SIG_BLOCK 0
#define SIG_UNBLOCK 1
#define SIG_SETMASK 2

typedef unsigned long long sigset_t;

struct sigaction {
  void (*sa_handler)(int);
  sigset_t sa_mask;
  int sa_flags;
};

int sigemptyset(sigset_t *set);
int sigfillset(sigset_t *set);
int sigaddset(sigset_t *set, int sig);
int sigdelset(sigset_t *set, int sig);
int sigismember(const sigset_t *set, int sig);
int sigaction(int sig, const struct sigaction *action, struct sigaction *old);
int pthread_sigmask(int how, const sigset_t *set, sigset_t *old);
int kill(pid_t pid, int sig);

#endif
