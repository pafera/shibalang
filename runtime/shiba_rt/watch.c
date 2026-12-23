// The shibalang runtime: file-system watching for `std::fs::Watcher`.
//
// `inotify` on Linux, `kqueue` `EVFILT_VNODE` elsewhere (one descriptor per
// watched entry), `ENOTSUP` on wasi. Events queue per watcher; an event for a
// path already queued merges into it. Every call returns a negative errno on
// failure. A watcher is used by one thread at a time.

#ifdef __linux__
#define _GNU_SOURCE
#endif

#include <errno.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

enum { KIND_CREATE, KIND_MODIFY, KIND_REMOVE, KIND_RENAME, KIND_OTHER };

// Windows: `ENOTSUP` until `ReadDirectoryChangesW` (docs/windows.md).
#if defined(__wasi__) || defined(_WIN32)

int shiba_rt_watch_new(const char *path, size_t len, int recursive, void **out) {
  (void)path;
  (void)len;
  (void)recursive;
  *out = NULL;
  return -ENOTSUP;
}

int shiba_rt_watch_next(void *handle, int64_t timeout_ms, uint8_t *buf, size_t cap, size_t *len,
                        int *kind) {
  (void)handle;
  (void)timeout_ms;
  (void)buf;
  (void)cap;
  (void)len;
  (void)kind;
  return -ENOTSUP;
}

void shiba_rt_watch_close(void *handle) { (void)handle; }

#else

#include <dirent.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

// A call that may block outside the virtual clock (thread.c); one
// relaxed load unpaused.
extern int shiba_rt_vc_mode;
uint64_t shiba_rt_io_begin(void);
void shiba_rt_io_end(uint64_t token);
#define SHIBA_BLOCKING(stmt)                                                   \
  do {                                                                         \
    uint64_t io_ = __atomic_load_n(&shiba_rt_vc_mode, __ATOMIC_RELAXED) == 1   \
                       ? shiba_rt_io_begin()                                   \
                       : 0;                                                    \
    stmt;                                                                      \
    shiba_rt_io_end(io_);                                                      \
  } while (0)

// ---- the event queue --------------------------------------------------------

typedef struct {
  char *path;
  size_t len;
  int kind;
} event;

typedef struct {
  event *items;
  size_t head;
  size_t count;
  size_t cap;
} queue;

// `old` then `new` for one path, as one event.
static int merge(int old, int new) {
  if (old == KIND_CREATE && new == KIND_MODIFY) {
    return KIND_CREATE;
  }
  if (old == KIND_REMOVE && new == KIND_CREATE) {
    return KIND_MODIFY;
  }
  return new;
}

#define QUEUE_CAP 4096

static int push(queue *q, const char *path, size_t len, int kind) {
  if (q->count - q->head > QUEUE_CAP) {
    return 0; // `collapse` replaces them all: bounds time and memory
  }
  for (size_t i = q->head; i < q->count; i++) {
    if (q->items[i].len == len && memcmp(q->items[i].path, path, len) == 0) {
      q->items[i].kind = merge(q->items[i].kind, kind);
      return 0;
    }
  }
  if (q->count == q->cap && q->head > 0) {
    // Reuse the taken slots, or a reader that never empties the queue grows it forever.
    memmove(q->items, q->items + q->head, (q->count - q->head) * sizeof *q->items);
    q->count -= q->head;
    q->head = 0;
  }
  if (q->count == q->cap) {
    size_t cap = q->cap ? q->cap * 2 : 16;
    event *items = realloc(q->items, cap * sizeof *items);
    if (items == NULL) {
      return -ENOMEM;
    }
    q->items = items;
    q->cap = cap;
  }
  char *copy = malloc(len + 1);
  if (copy == NULL) {
    return -ENOMEM;
  }
  memcpy(copy, path, len);
  copy[len] = 0;
  q->items[q->count++] = (event){copy, len, kind};
  return 0;
}

// Bounds per call: fill rounds, and queued events before one overflow stands for all.
#define DRAIN_ROUNDS 16

static int collapse(queue *q, const char *root, size_t len) {
  if (root == NULL || q->count - q->head <= QUEUE_CAP) {
    return 0;
  }
  for (size_t i = q->head; i < q->count; i++) {
    free(q->items[i].path);
  }
  q->head = 0;
  q->count = 0;
  return push(q, root, len, KIND_OTHER);
}

static void queue_free(queue *q) {
  for (size_t i = q->head; i < q->count; i++) {
    free(q->items[i].path);
  }
  free(q->items);
}

// `dir/name`, malloc'd, or NULL.
static char *join(const char *dir, size_t dir_len, const char *name, size_t *len) {
  size_t name_len = strlen(name);
  int slash = dir_len > 0 && dir[dir_len - 1] != '/';
  char *out = malloc(dir_len + slash + name_len + 1);
  if (out == NULL) {
    return NULL;
  }
  memcpy(out, dir, dir_len);
  if (slash) {
    out[dir_len] = '/';
  }
  memcpy(out + dir_len + slash, name, name_len + 1);
  *len = dir_len + slash + name_len;
  return out;
}

static int skip_name(const char *name) {
  return name[0] == '.' && (name[1] == 0 || (name[1] == '.' && name[2] == 0));
}

static int64_t now_ms(void) {
  struct timespec ts;
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

// The root path without trailing slashes ("/" stays).
static char *root_copy(const char *path, size_t len, size_t *out_len) {
  while (len > 1 && path[len - 1] == '/') {
    len--;
  }
  if (len == 0 || memchr(path, 0, len) != NULL) {
    return NULL;
  }
  char *out = malloc(len + 1);
  if (out == NULL) {
    return NULL;
  }
  memcpy(out, path, len);
  out[len] = 0;
  *out_len = len;
  return out;
}

#ifdef __linux__

// ---- inotify ----------------------------------------------------------------

#include <poll.h>
#include <sys/inotify.h>

#define WATCH_MASK                                                                                 \
  (IN_CREATE | IN_DELETE | IN_MODIFY | IN_ATTRIB | IN_MOVED_FROM | IN_MOVED_TO | IN_DELETE_SELF |  \
   IN_MOVE_SELF)

typedef struct {
  int wd;
  char *path;
  size_t len;
} dir_watch;

typedef struct {
  int fd;
  int recursive;
  int root_wd;
  int root_dir;
  dir_watch *dirs;
  size_t ndirs;
  size_t cap;
  queue q;
} watcher;

static dir_watch *find_wd(watcher *w, int wd) {
  for (size_t i = 0; i < w->ndirs; i++) {
    if (w->dirs[i].wd == wd) {
      return &w->dirs[i];
    }
  }
  return NULL;
}

// Watch `path` (a copy is taken); the wd or -errno.
static int add_one(watcher *w, const char *path, size_t len, uint32_t extra) {
  int wd = inotify_add_watch(w->fd, path, WATCH_MASK | extra);
  if (wd < 0) {
    return -errno;
  }
  char *copy = malloc(len + 1);
  if (copy == NULL) {
    return -ENOMEM;
  }
  memcpy(copy, path, len + 1);
  dir_watch *old = find_wd(w, wd);
  if (old != NULL) {
    free(old->path);
    old->path = copy;
    old->len = len;
    return wd;
  }
  if (w->ndirs == w->cap) {
    size_t cap = w->cap ? w->cap * 2 : 16;
    dir_watch *dirs = realloc(w->dirs, cap * sizeof *dirs);
    if (dirs == NULL) {
      free(copy);
      return -ENOMEM;
    }
    w->dirs = dirs;
    w->cap = cap;
  }
  w->dirs[w->ndirs++] = (dir_watch){wd, copy, len};
  return wd;
}

// Watch the directory `path` and those under it; `report` queues a Create
// for every entry found (made before the watch was in place).
static int add_tree(watcher *w, const char *path, size_t len, int report) {
  int wd = add_one(w, path, len, IN_ONLYDIR | IN_DONT_FOLLOW);
  if (wd < 0) {
    // Gone again, or not a directory any more: nothing to watch.
    return (wd == -ENOENT || wd == -ENOTDIR) ? 0 : wd;
  }
  DIR *dir = opendir(path);
  if (dir == NULL) {
    return 0;
  }
  struct dirent *entry;
  int err = 0;
  while (err == 0 && (entry = readdir(dir)) != NULL) {
    if (skip_name(entry->d_name)) {
      continue;
    }
    size_t child_len;
    char *child = join(path, len, entry->d_name, &child_len);
    if (child == NULL) {
      err = -ENOMEM;
      break;
    }
    if (report) {
      err = push(&w->q, child, child_len, KIND_CREATE);
    }
    struct stat st;
    if (err == 0 && lstat(child, &st) == 0 && S_ISDIR(st.st_mode)) {
      err = add_tree(w, child, child_len, report);
    }
    free(child);
  }
  closedir(dir);
  return err;
}

// Watch the directories under the root `path` (not the root itself, which
// may be a symlink).
static int add_children(watcher *w, const char *path, size_t len) {
  DIR *dir = opendir(path);
  if (dir == NULL) {
    return -errno;
  }
  struct dirent *entry;
  int err = 0;
  while (err == 0 && (entry = readdir(dir)) != NULL) {
    if (skip_name(entry->d_name)) {
      continue;
    }
    size_t child_len;
    char *child = join(path, len, entry->d_name, &child_len);
    if (child == NULL) {
      err = -ENOMEM;
      break;
    }
    struct stat st;
    if (lstat(child, &st) == 0 && S_ISDIR(st.st_mode)) {
      err = add_tree(w, child, child_len, 0);
    }
    free(child);
  }
  closedir(dir);
  return err;
}

// Forget the watches on `path` and under it.
static void drop_tree(watcher *w, const char *path, size_t len) {
  size_t i = 0;
  while (i < w->ndirs) {
    dir_watch *d = &w->dirs[i];
    if (d->wd != w->root_wd && d->len >= len && memcmp(d->path, path, len) == 0 &&
        (d->len == len || d->path[len] == '/')) {
      inotify_rm_watch(w->fd, d->wd);
      free(d->path);
      w->dirs[i] = w->dirs[--w->ndirs];
    } else {
      i++;
    }
  }
}

static void watcher_free(watcher *w) {
  if (w->fd >= 0) {
    close(w->fd);
  }
  for (size_t i = 0; i < w->ndirs; i++) {
    free(w->dirs[i].path);
  }
  free(w->dirs);
  queue_free(&w->q);
  free(w);
}

int shiba_rt_watch_new(const char *path, size_t len, int recursive, void **out) {
  *out = NULL;
  size_t root_len;
  char *root = root_copy(path, len, &root_len);
  if (root == NULL) {
    return len == 0 ? -ENOENT : -EINVAL;
  }
  watcher *w = calloc(1, sizeof *w);
  if (w == NULL) {
    free(root);
    return -ENOMEM;
  }
  w->recursive = recursive;
  w->fd = inotify_init1(IN_NONBLOCK | IN_CLOEXEC);
  int err = w->fd < 0 ? -errno : 0;
  struct stat st;
  if (err == 0 && stat(root, &st) != 0) {
    err = -errno;
  }
  if (err == 0) {
    w->root_wd = add_one(w, root, root_len, 0);
    err = w->root_wd < 0 ? w->root_wd : 0;
  }
  if (err == 0 && recursive && S_ISDIR(st.st_mode)) {
    w->root_dir = 1;
    err = add_children(w, root, root_len);
  }
  free(root);
  if (err != 0) {
    watcher_free(w);
    return err;
  }
  *out = w;
  return 0;
}

static void root_path(watcher *w, const char **path, size_t *len) {
  dir_watch *root = find_wd(w, w->root_wd);
  if (root != NULL) {
    *path = root->path;
    *len = root->len;
  }
}

// Read what the kernel has, waiting up to `timeout_ms` (-1 forever): the
// number of raw events, or -errno.
static int fill(watcher *w, int timeout_ms) {
  struct pollfd pfd = {w->fd, POLLIN, 0};
  int ready;
  SHIBA_BLOCKING(ready = poll(&pfd, 1, timeout_ms));
  if (ready < 0) {
    return errno == EINTR ? 0 : -errno;
  }
  if (ready == 0) {
    return 0;
  }
  char buf[16384] __attribute__((aligned(__alignof__(struct inotify_event))));
  ssize_t n = read(w->fd, buf, sizeof buf);
  if (n < 0) {
    return (errno == EAGAIN || errno == EINTR) ? 0 : -errno;
  }
  int count = 0;
  // The first error, after the whole buffer: the events after it are not lost.
  int first = 0;
  int err = 0;
  for (char *at = buf; at < buf + n; first = first < 0 ? first : err) {
    struct inotify_event *ev = (struct inotify_event *)at;
    at += sizeof *ev + ev->len;
    count++;
    err = 0;
    if (ev->mask & IN_Q_OVERFLOW) {
      dir_watch *root = find_wd(w, w->root_wd);
      if (root != NULL) {
        size_t len = root->len;
        char *copy = strdup(root->path);
        err = copy == NULL ? -ENOMEM : push(&w->q, copy, len, KIND_OTHER);
        // Directories made while events were lost are watched from now on.
        if (err == 0 && w->recursive && w->root_dir) {
          err = add_children(w, copy, len);
          err = (err == -ENOENT || err == -ENOTDIR) ? 0 : err;
        }
        free(copy);
      }
    }
    dir_watch *d = find_wd(w, ev->wd);
    if (d == NULL) {
      continue;
    }
    if (ev->mask & IN_IGNORED) {
      if (ev->wd != w->root_wd) {
        free(d->path);
        *d = w->dirs[--w->ndirs];
      }
      continue;
    }
    if (ev->len == 0 || ev->name[0] == 0) {
      // The watched path itself: only the root reports.
      if (ev->wd == w->root_wd) {
        if (ev->mask & IN_DELETE_SELF) {
          err = push(&w->q, d->path, d->len, KIND_REMOVE);
        } else if (ev->mask & IN_MOVE_SELF) {
          err = push(&w->q, d->path, d->len, KIND_RENAME);
        } else if (ev->mask & (IN_MODIFY | IN_ATTRIB)) {
          err = push(&w->q, d->path, d->len, KIND_MODIFY);
        }
      }
      continue;
    }
    size_t len;
    char *path = join(d->path, d->len, ev->name, &len);
    if (path == NULL) {
      err = -ENOMEM;
      continue;
    }
    int is_dir = (ev->mask & IN_ISDIR) != 0;
    if (ev->mask & (IN_CREATE | IN_MOVED_TO)) {
      err = push(&w->q, path, len, KIND_CREATE);
      if (err == 0 && is_dir && w->recursive) {
        err = add_tree(w, path, len, 1);
      }
    } else if (ev->mask & IN_DELETE) {
      err = push(&w->q, path, len, KIND_REMOVE);
    } else if (ev->mask & IN_MOVED_FROM) {
      err = push(&w->q, path, len, KIND_RENAME);
      if (is_dir && w->recursive) {
        drop_tree(w, path, len);
      }
    } else if (ev->mask & (IN_MODIFY | IN_ATTRIB)) {
      err = push(&w->q, path, len, KIND_MODIFY);
    }
    free(path);
  }
  return first < 0 ? first : count;
}

#else

// ---- kqueue -----------------------------------------------------------------

#include <sys/event.h>
#include <sys/resource.h>
#include <sys/time.h>

#ifndef O_EVTONLY
#define O_EVTONLY O_RDONLY
#endif
#ifndef O_SYMLINK
#define O_SYMLINK O_NOFOLLOW
#endif

#define VNODE_MASK (NOTE_WRITE | NOTE_EXTEND | NOTE_ATTRIB | NOTE_DELETE | NOTE_RENAME | NOTE_LINK)

// A watched entry: the root, or something in a scanned directory.
typedef struct {
  int fd; // -1 for a free slot
  char *path;
  size_t len;
  dev_t dev;
  ino_t ino;
  int parent; // -1 for the root
  int is_dir;
  int scanned; // its entries are watched too
  int dirty;   // bits: 1 rescan, 2 seen by a scan, 4 deleted, 8 renamed
} node;

typedef struct {
  int kq;
  int recursive;
  node *nodes;
  size_t nnodes;
  size_t cap;
  queue q;
} watcher;

// One descriptor per entry: lift the soft limit to the hard one, as Rust's
// std does at startup on macOS.
static void raise_nofile(void) {
  struct rlimit lim;
  if (getrlimit(RLIMIT_NOFILE, &lim) != 0) {
    return;
  }
  rlim_t want = lim.rlim_max;
#ifdef OPEN_MAX
  if (want > OPEN_MAX) {
    want = OPEN_MAX;
  }
#endif
  if (lim.rlim_cur < want) {
    rlim_t old = lim.rlim_cur;
    lim.rlim_cur = want;
    // Older macOS refuses more than OPEN_MAX (10240).
    if (setrlimit(RLIMIT_NOFILE, &lim) != 0 && old < 10240 && want > 10240) {
      lim.rlim_cur = 10240;
      setrlimit(RLIMIT_NOFILE, &lim);
    }
  }
}

// Watch `path` (taking ownership of it); its index, or -errno.
extern void shiba_rt_fd_lock(void);
extern void shiba_rt_fd_unlock(void);

static int add_node(watcher *w, char *path, size_t len, int parent, int follow, int special) {
  struct stat st;
  // Specials are never opened (a FIFO open can block); a /dev/null fd holds the slot.
  int fd = special ? open("/dev/null", O_RDONLY | O_CLOEXEC)
                   : open(path, O_EVTONLY | O_CLOEXEC | O_NONBLOCK | (follow ? 0 : O_SYMLINK));
  if (fd < 0 || (special ? lstat(path, &st) : fstat(fd, &st)) != 0) {
    int err = -errno;
    if (fd >= 0) {
      close(fd);
    }
    free(path);
    return err;
  }
  size_t at = 0;
  while (at < w->nnodes && w->nodes[at].fd >= 0) {
    at++;
  }
  if (at == w->nnodes) {
    if (w->nnodes == w->cap) {
      size_t cap = w->cap ? w->cap * 2 : 16;
      node *nodes = realloc(w->nodes, cap * sizeof *nodes);
      if (nodes == NULL) {
        close(fd);
        free(path);
        return -ENOMEM;
      }
      w->nodes = nodes;
      w->cap = cap;
    }
    w->nnodes++;
  }
  struct kevent change;
  EV_SET(&change, fd, EVFILT_VNODE, EV_ADD | EV_CLEAR, VNODE_MASK, 0, (void *)(intptr_t)at);
  if (!special && kevent(w->kq, &change, 1, NULL, 0, NULL) < 0) {
    int err = -errno;
    close(fd);
    free(path);
    w->nodes[at].fd = -1;
    w->nodes[at].path = NULL;
    return err;
  }
  int is_dir = S_ISDIR(st.st_mode);
  int scanned = is_dir && (parent < 0 || w->recursive);
  w->nodes[at] = (node){fd, path, len, st.st_dev, st.st_ino, parent, is_dir, scanned, 0};
  return (int)at;
}

// Stop watching node `at` and everything under it.
static void drop_node(watcher *w, int at) {
  for (size_t i = 0; i < w->nnodes; i++) {
    if (w->nodes[i].fd >= 0 && w->nodes[i].parent == at) {
      drop_node(w, (int)i);
    }
  }
  close(w->nodes[at].fd);
  free(w->nodes[at].path);
  w->nodes[at].fd = -1;
  w->nodes[at].path = NULL;
}

// Compare directory `at` with its entries on disk; `report` queues events.
static int scan(watcher *w, int at, int report) {
  char *dir_path = w->nodes[at].path;
  size_t dir_len = w->nodes[at].len;
  // A directory that is gone has no entries left.
  DIR *dir = opendir(dir_path);
  if (dir == NULL && errno != ENOENT && errno != ENOTDIR) {
    return 0;
  }
  struct dirent *entry;
  int err = 0;
  while (dir != NULL && err == 0 && (entry = readdir(dir)) != NULL) {
    if (skip_name(entry->d_name)) {
      continue;
    }
    size_t len;
    char *path = join(dir_path, dir_len, entry->d_name, &len);
    if (path == NULL) {
      err = -ENOMEM;
      break;
    }
    struct stat st;
    if (lstat(path, &st) != 0) {
      free(path);
      continue;
    }
    int found = -1;
    for (size_t i = 0; i < w->nnodes; i++) {
      node *n = &w->nodes[i];
      if (n->fd >= 0 && n->parent == at && n->len == len && memcmp(n->path, path, len) == 0) {
        found = (int)i;
        break;
      }
    }
    if (found >= 0 && w->nodes[found].ino == st.st_ino && w->nodes[found].dev == st.st_dev) {
      w->nodes[found].dirty |= 2;
      free(path);
      continue;
    }
    if (found >= 0) {
      drop_node(w, found); // replaced under the same name
    }
    if (report) {
      err = push(&w->q, path, len, KIND_CREATE);
    }
    int child = err == 0 ? add_node(w, path, len, at, 0, S_ISFIFO(st.st_mode) || S_ISCHR(st.st_mode) ||
                                                    S_ISBLK(st.st_mode) || S_ISSOCK(st.st_mode))
                     : (free(path), err);
    if (child == -ENOENT || child == -ELOOP) {
      continue;
    }
    if (child < 0) {
      err = child;
      break;
    }
    w->nodes[child].dirty |= 2;
    if (w->nodes[child].scanned) {
      err = scan(w, child, report);
    }
  }
  if (dir != NULL) {
    closedir(dir);
  }
  for (size_t i = 0; i < w->nnodes; i++) {
    node *n = &w->nodes[i];
    if (n->fd < 0 || n->parent != at) {
      continue;
    }
    if (n->dirty & 2) {
      n->dirty &= ~2;
      continue;
    }
    if (report && err == 0) {
      // Without a flag: still linked somewhere means moved.
      struct stat st;
      int moved = (n->dirty & 8) ||
                  (!(n->dirty & 4) && fstat(n->fd, &st) == 0 && st.st_nlink > 0);
      if (!moved && n->scanned) {
        err = scan(w, (int)i, 1); // its deleted entries first
        n = &w->nodes[i];
      }
      if (err == 0) {
        err = push(&w->q, n->path, n->len, moved ? KIND_RENAME : KIND_REMOVE);
      }
    }
    drop_node(w, (int)i);
  }
  return err;
}

static void watcher_free(watcher *w) {
  for (size_t i = 0; i < w->nnodes; i++) {
    if (w->nodes[i].fd >= 0) {
      close(w->nodes[i].fd);
      free(w->nodes[i].path);
    }
  }
  free(w->nodes);
  if (w->kq >= 0) {
    close(w->kq);
  }
  queue_free(&w->q);
  free(w);
}

static void root_path(watcher *w, const char **path, size_t *len) {
  if (w->nnodes > 0 && w->nodes[0].fd >= 0) {
    *path = w->nodes[0].path;
    *len = w->nodes[0].len;
  }
}

int shiba_rt_watch_new(const char *path, size_t len, int recursive, void **out) {
  *out = NULL;
  size_t root_len;
  char *root = root_copy(path, len, &root_len);
  if (root == NULL) {
    return len == 0 ? -ENOENT : -EINVAL;
  }
  watcher *w = calloc(1, sizeof *w);
  if (w == NULL) {
    free(root);
    return -ENOMEM;
  }
  w->recursive = recursive;
  raise_nofile();
  shiba_rt_fd_lock();
  w->kq = kqueue();
  if (w->kq >= 0) {
    fcntl(w->kq, F_SETFD, FD_CLOEXEC);
  }
  shiba_rt_fd_unlock();
  int err = 0;
  if (w->kq < 0) {
    err = -errno;
    free(root);
  } else {
    int at = add_node(w, root, root_len, -1, 1, 0);
    if (at < 0) {
      err = at;
    } else if (w->nodes[at].scanned) {
      err = scan(w, at, 0);
    }
  }
  if (err != 0) {
    watcher_free(w);
    return err;
  }
  *out = w;
  return 0;
}

// Read what the kernel has, waiting up to `timeout_ms` (-1 forever): the
// number of raw events, or -errno.
static int fill(watcher *w, int timeout_ms) {
  struct kevent events[64];
  struct timespec ts = {timeout_ms / 1000, (long)(timeout_ms % 1000) * 1000000};
  int total = 0;
  int err = 0;
  // Every pending change to an entry first, then the rescans of changed
  // directories, so a vanished entry's own delete or rename is known.
  for (;;) {
    int n;
    SHIBA_BLOCKING(n = kevent(w->kq, NULL, 0, events, 64,
                              timeout_ms < 0 && total == 0 ? NULL : &ts));
    if (n < 0) {
      if (errno == EINTR) {
        break;
      }
      return -errno;
    }
    if (n == 0) {
      break;
    }
    total += n;
    ts.tv_sec = 0;
    ts.tv_nsec = 0;
    for (int i = 0; i < n && err == 0; i++) {
      size_t at = (size_t)(intptr_t)events[i].udata;
      if (at >= w->nnodes || w->nodes[at].fd != (int)events[i].ident) {
        continue;
      }
      node *nd = &w->nodes[at];
      unsigned flags = events[i].fflags;
      nd->dirty |= ((flags & NOTE_DELETE) ? 4 : 0) | ((flags & NOTE_RENAME) ? 8 : 0);
      if (nd->parent < 0 && (flags & (NOTE_DELETE | NOTE_RENAME))) {
        err = push(&w->q, nd->path, nd->len, (flags & NOTE_DELETE) ? KIND_REMOVE : KIND_RENAME);
        continue;
      }
      if (nd->scanned && (flags & (NOTE_WRITE | NOTE_LINK))) {
        nd->dirty |= 1;
      }
      unsigned modify = nd->is_dir ? NOTE_ATTRIB : (NOTE_WRITE | NOTE_EXTEND | NOTE_ATTRIB);
      if (flags & modify) {
        err = push(&w->q, nd->path, nd->len, KIND_MODIFY);
      }
    }
    if (err < 0) {
      return err;
    }
  }
  // A deleted or moved directory is its parent's to report.
  for (size_t i = 0; i < w->nnodes && err == 0; i++) {
    node *nd = &w->nodes[i];
    if (nd->fd >= 0 && (nd->dirty & 1) && (nd->parent < 0 || !(nd->dirty & 12))) {
      nd->dirty &= ~1;
      err = scan(w, (int)i, 1);
    }
  }
  return err < 0 ? err : total;
}

#endif

int shiba_rt_watch_next(void *handle, int64_t timeout_ms, uint8_t *buf, size_t cap, size_t *len,
                        int *kind) {
  watcher *w = handle;
  queue *q = &w->q;
  int64_t now = now_ms();
  // Past i64 range is forever (no signed overflow).
  int64_t deadline = timeout_ms < 0 || timeout_ms > INT64_MAX - now ? -1 : now + timeout_ms;
  while (q->head == q->count) {
    int wait = -1;
    if (deadline >= 0) {
      int64_t left = deadline - now_ms();
      if (left < 0) {
        left = 0;
      }
      wait = left > INT32_MAX ? INT32_MAX : (int)left;
    }
    int got = fill(w, wait);
    if (got < 0) {
      return got;
    }
    if (q->head == q->count && deadline >= 0 && now_ms() >= deadline) {
      return 0;
    }
  }
  // Take in what else is ready so it merges with what is queued.
  for (int round = 0; round < DRAIN_ROUNDS; round++) {
    int got = fill(w, 0);
    if (got < 0) {
      return got;
    }
    if (got == 0) {
      break;
    }
  }
  const char *root = NULL;
  size_t root_len = 0;
  root_path(w, &root, &root_len);
  int cerr = collapse(q, root, root_len);
  if (cerr < 0) {
    return cerr;
  }
  event *e = &q->items[q->head];
  *len = e->len;
  if (e->len > cap) {
    return 2; // `len` is the size needed; the event stays queued
  }
  memcpy(buf, e->path, e->len);
  *kind = e->kind;
  free(e->path);
  q->head++;
  if (q->head == q->count) {
    q->head = 0;
    q->count = 0;
  }
  return 1;
}

void shiba_rt_watch_close(void *handle) {
  if (handle != NULL) {
    watcher_free(handle);
  }
}

#endif
