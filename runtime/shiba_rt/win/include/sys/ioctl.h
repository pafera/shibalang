// POSIX <sys/ioctl.h> on Win32: only `TIOCGWINSZ` (the console's size).
#ifndef SHIBA_WIN_SYS_IOCTL_H
#define SHIBA_WIN_SYS_IOCTL_H

#include "shiba_win.h"

#define TIOCGWINSZ 0x5413
#define TIOCSWINSZ 0x5414

struct winsize {
  unsigned short ws_row;
  unsigned short ws_col;
  unsigned short ws_xpixel;
  unsigned short ws_ypixel;
};

int ioctl(int fd, unsigned long request, ...);

#endif
