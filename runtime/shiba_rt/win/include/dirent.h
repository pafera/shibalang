// POSIX <dirent.h> on Win32 (docs/windows.md): FindFirstFileExW behind
// `opendir`, names in UTF-8. Implemented in win/fs.c.
#ifndef SHIBA_WIN_DIRENT_H
#define SHIBA_WIN_DIRENT_H

#include "shiba_win.h"

#define DT_UNKNOWN 0
#define DT_FIFO 1
#define DT_CHR 2
#define DT_DIR 4
#define DT_BLK 6
#define DT_REG 8
#define DT_LNK 10
#define DT_SOCK 12

struct dirent {
  unsigned long long d_ino;
  unsigned char d_type;
  char d_name[1024];
};

typedef struct shiba_win_dir DIR;

DIR *opendir(const char *path);
struct dirent *readdir(DIR *dir);
int closedir(DIR *dir);
void rewinddir(DIR *dir);

#endif
