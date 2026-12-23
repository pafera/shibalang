// POSIX <pwd.h> on Win32: there are no Unix users; lookups fail with ENOSYS.
#ifndef SHIBA_WIN_PWD_H
#define SHIBA_WIN_PWD_H

#include <stddef.h>

#include "shiba_win.h"

struct passwd {
  char *pw_name;
  char *pw_passwd;
  uid_t pw_uid;
  gid_t pw_gid;
  char *pw_gecos;
  char *pw_dir;
  char *pw_shell;
};

int getpwnam_r(const char *name, struct passwd *pwd, char *buffer, size_t len,
               struct passwd **result);
int getpwuid_r(uid_t uid, struct passwd *pwd, char *buffer, size_t len,
               struct passwd **result);

#endif
