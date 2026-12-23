// POSIX <poll.h> on Win32 (docs/windows.md), for CRT descriptors (files,
// pipes, the console). Not for sockets: Winsock's own <winsock2.h> declares a
// different `struct pollfd`; do not include both in one file. win/fd.c.
#ifndef SHIBA_WIN_POLL_H
#define SHIBA_WIN_POLL_H

#include "shiba_win.h"

#define POLLIN 0x001
#define POLLPRI 0x002
#define POLLOUT 0x004
#define POLLERR 0x008
#define POLLHUP 0x010
#define POLLNVAL 0x020

typedef unsigned long nfds_t;

struct pollfd {
  int fd;
  short events;
  short revents;
};

int poll(struct pollfd *fds, nfds_t count, int timeout_ms);

#endif
