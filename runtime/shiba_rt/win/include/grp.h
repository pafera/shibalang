// POSIX <grp.h> on Win32: there are no Unix groups; lookups fail with ENOSYS.
#ifndef SHIBA_WIN_GRP_H
#define SHIBA_WIN_GRP_H

#include <stddef.h>

#include "shiba_win.h"

struct group {
  char *gr_name;
  char *gr_passwd;
  gid_t gr_gid;
  char **gr_mem;
};

int getgrnam_r(const char *name, struct group *grp, char *buffer, size_t len,
               struct group **result);
int getgrgid_r(gid_t gid, struct group *grp, char *buffer, size_t len,
               struct group **result);

#endif
