// POSIX <termios.h> on Win32: no line discipline; `tcgetattr`/`tcsetattr`
// fail with ENOTTY. The console is driven through `ioctl` and win/fd.c.
#ifndef SHIBA_WIN_TERMIOS_H
#define SHIBA_WIN_TERMIOS_H

#include "shiba_win.h"

typedef unsigned int tcflag_t;
typedef unsigned char cc_t;
typedef unsigned int speed_t;

#define NCCS 32
#define TCSANOW 0
#define TCSADRAIN 1
#define TCSAFLUSH 2

struct termios {
  tcflag_t c_iflag;
  tcflag_t c_oflag;
  tcflag_t c_cflag;
  tcflag_t c_lflag;
  cc_t c_cc[NCCS];
};

int tcgetattr(int fd, struct termios *term);
int tcsetattr(int fd, int action, const struct termios *term);

#endif
