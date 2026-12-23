// The shibalang runtime: TCP and UDP sockets for `std::net`.
//
// Every call returns a negative errno on failure; a failed name lookup is
// `-(SHIBA_NET_ELOOKUP + index)`, with `index` naming the EAI code
// `shiba_rt_gai_text` renders. No global mutable state: every call is
// thread-safe.
//
// Windows: win/net.c (Winsock, and an AFD-poll completion port for the
// poller), so nothing here is compiled there.

#if defined(_WIN32)
// win/net.c
#elif !defined(__wasi__)

#ifdef __linux__
#define _GNU_SOURCE
#endif

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/types.h>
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

// Not an errno on any supported platform.
#define SHIBA_NET_ELOOKUP 100000

#ifdef MSG_NOSIGNAL
#define SHIBA_SEND_FLAGS MSG_NOSIGNAL
#else
#define SHIBA_SEND_FLAGS 0
#endif

// Mark `fd` close-on-exec if `cloexec` and, on macOS, SIGPIPE-free.
static int prepare(int fd, int cloexec) {
  if (cloexec && fcntl(fd, F_SETFD, FD_CLOEXEC) < 0) {
    return -errno;
  }
#ifdef SO_NOSIGPIPE
  int one = 1;
  if (setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof one) < 0) {
    return -errno;
  }
#endif
  return 0;
}

extern void shiba_rt_fd_lock(void);
extern void shiba_rt_fd_unlock(void);

static int open_socket(int family, int type) {
#ifdef SOCK_CLOEXEC
  int fd = socket(family, type | SOCK_CLOEXEC, 0);
  int cloexec = 0;
#else
  // No atomic form: the fork lock covers `socket` + `fcntl`.
  shiba_rt_fd_lock();
  int fd = socket(family, type, 0);
  int cloexec = 1;
#endif
  if (fd < 0) {
    int err = -errno;
#ifndef SOCK_CLOEXEC
    shiba_rt_fd_unlock();
#endif
    return err;
  }
  int err = prepare(fd, cloexec);
#ifndef SOCK_CLOEXEC
  shiba_rt_fd_unlock();
#endif
  if (err < 0) {
    close(fd);
    return err;
  }
  return fd;
}

// Split "host:port" or "[v6]:port" into a NUL-terminated host and port.
static int split(const char *text, size_t len, char *host, size_t cap, char *port) {
  if (len == 0 || len >= cap) {
    return -EINVAL;
  }
  size_t colon = len;
  while (colon > 0 && text[colon - 1] != ':') {
    colon--;
  }
  if (colon == 0) {
    return -EINVAL;
  }
  colon--;
  size_t digits = len - colon - 1;
  if (digits == 0 || digits > 5) {
    return -EINVAL;
  }
  unsigned long value = 0;
  for (size_t i = colon + 1; i < len; i++) {
    if (text[i] < '0' || text[i] > '9') {
      return -EINVAL;
    }
    value = value * 10 + (unsigned long)(text[i] - '0');
  }
  if (value > 65535) {
    return -EINVAL;
  }
  memcpy(port, text + colon + 1, digits);
  port[digits] = 0;
  size_t start = 0;
  size_t end = colon;
  if (end > 0 && text[0] == '[') {
    if (text[end - 1] != ']') {
      return -EINVAL;
    }
    start = 1;
    end--;
  }
  if (end <= start) {
    return -EINVAL;
  }
  for (size_t i = start; i < end; i++) {
    if (text[i] == 0 || text[i] == '[' || text[i] == ']' || (start == 0 && text[i] == ':')) {
      return -EINVAL;
    }
  }
  memcpy(host, text + start, end - start);
  host[end - start] = 0;
  return 0;
}

/* ---- lookup errors ---- */
// A lookup failure keeps its EAI code: the returned code is
// `-(SHIBA_NET_ELOOKUP + index)`, `index` being the platform-neutral number
// below, so `gai_strerror` can name it on the far side of the ABI.
static int eai_index(int rc) {
  if (rc == EAI_AGAIN) {
    return 1;
  }
  if (rc == EAI_BADFLAGS) {
    return 2;
  }
  if (rc == EAI_FAMILY) {
    return 4;
  }
  if (rc == EAI_MEMORY) {
    return 5;
  }
#ifdef EAI_NODATA
  if (rc == EAI_NODATA) {
    return 6;
  }
#endif
  if (rc == EAI_NONAME) {
    return 7;
  }
  if (rc == EAI_SERVICE) {
    return 8;
  }
  if (rc == EAI_SOCKTYPE) {
    return 9;
  }
  if (rc == EAI_SYSTEM) {
    return 10;
  }
#ifdef EAI_OVERFLOW
  if (rc == EAI_OVERFLOW) {
    return 11;
  }
#endif
#ifdef EAI_ADDRFAMILY
  if (rc == EAI_ADDRFAMILY) {
    return 12;
  }
#endif
  return 3;
}

// The platform EAI code `index` names; 3 (`EAI_FAIL`) when unknown.
static int eai_value(int index) {
  switch (index) {
  case 1:
    return EAI_AGAIN;
  case 2:
    return EAI_BADFLAGS;
  case 4:
    return EAI_FAMILY;
  case 5:
    return EAI_MEMORY;
#ifdef EAI_NODATA
  case 6:
    return EAI_NODATA;
#endif
  case 7:
    return EAI_NONAME;
  case 8:
    return EAI_SERVICE;
  case 9:
    return EAI_SOCKTYPE;
  case 10:
    return EAI_SYSTEM;
#ifdef EAI_OVERFLOW
  case 11:
    return EAI_OVERFLOW;
#endif
#ifdef EAI_ADDRFAMILY
  case 12:
    return EAI_ADDRFAMILY;
#endif
  default:
    return EAI_FAIL;
  }
}

/// The text of the EAI code the negative `code` carries, into `out`: its
/// length, or 0 when there is no room.
int shiba_rt_gai_text(int code, char *out, int cap) {
  if (out == NULL || cap <= 0) {
    return 0;
  }
  const char *text = gai_strerror(eai_value(-code - SHIBA_NET_ELOOKUP));
  size_t len = strlen(text);
  if (len > (size_t)(cap - 1)) {
    len = (size_t)(cap - 1);
  }
  memcpy(out, text, len);
  out[len] = 0;
  return (int)len;
}
/* ---- end ---- */

// Resolve `host` and `port` (NULL for none); `*out` must be freed with
// `freeaddrinfo`.
static int lookup(const char *host, const char *port, int type, int flags, int family,
                  struct addrinfo **out) {
  struct addrinfo hints;
  memset(&hints, 0, sizeof hints);
  hints.ai_family = family;
  hints.ai_socktype = type;
  hints.ai_flags = flags | AI_NUMERICSERV;
  int rc;
  SHIBA_BLOCKING(rc = getaddrinfo(host, port, &hints, out));
  if (rc == 0) {
    return 0;
  }
  if (rc == EAI_SYSTEM) {
    return errno != 0 ? -errno : -(SHIBA_NET_ELOOKUP + 10);
  }
  if (rc == EAI_MEMORY) {
    return -ENOMEM;
  }
  if (rc == EAI_NONAME && (flags & AI_NUMERICHOST)) {
    return -EINVAL;
  }
  return -(SHIBA_NET_ELOOKUP + eai_index(rc));
}

// Resolve `text`; `*out` must be freed with `freeaddrinfo`.
static int resolve(const char *text, size_t len, int type, int flags, int family,
                   struct addrinfo **out) {
  char host[512];
  char port[8];
  int err = split(text, len, host, sizeof host, port);
  if (err < 0) {
    return err;
  }
  return lookup(host, port, type, flags, family, out);
}

// Store `sa` as a family (4 or 6), 16 address bytes and a port.
static int store(const struct sockaddr *sa, uint8_t *family, uint8_t *ip, uint16_t *port) {
  memset(ip, 0, 16);
  if (sa->sa_family == AF_INET) {
    const struct sockaddr_in *v4 = (const struct sockaddr_in *)sa;
    *family = 4;
    memcpy(ip, &v4->sin_addr, 4);
    *port = ntohs(v4->sin_port);
    return 0;
  }
  if (sa->sa_family == AF_INET6) {
    const struct sockaddr_in6 *v6 = (const struct sockaddr_in6 *)sa;
    *family = 6;
    memcpy(ip, &v6->sin6_addr, 16);
    *port = ntohs(v6->sin6_port);
    return 0;
  }
  return -EAFNOSUPPORT;
}

// The inverse of `store`.
static socklen_t load(struct sockaddr_storage *ss, uint8_t family, const uint8_t *ip,
                      uint16_t port) {
  memset(ss, 0, sizeof *ss);
  if (family == 4) {
    struct sockaddr_in *v4 = (struct sockaddr_in *)ss;
    v4->sin_family = AF_INET;
    memcpy(&v4->sin_addr, ip, 4);
    v4->sin_port = htons(port);
    return sizeof *v4;
  }
  struct sockaddr_in6 *v6 = (struct sockaddr_in6 *)ss;
  v6->sin6_family = AF_INET6;
  memcpy(&v6->sin6_addr, ip, 16);
  v6->sin6_port = htons(port);
  return sizeof *v6;
}

/// Parse the numeric socket address `text` ("1.2.3.4:80", "[::1]:80").
int shiba_rt_net_parse(const char *text, size_t len, uint8_t *family, uint8_t *ip,
                       uint16_t *port) {
  struct addrinfo *list;
  int err = resolve(text, len, SOCK_STREAM, AI_NUMERICHOST, AF_UNSPEC, &list);
  if (err < 0) {
    return err;
  }
  err = store(list->ai_addr, family, ip, port);
  freeaddrinfo(list);
  return err;
}

/// Write the text of an address into `buf` (at least 64 bytes); its length.
int shiba_rt_net_format(uint8_t family, const uint8_t *ip, uint16_t port, char *buf) {
  char host[INET6_ADDRSTRLEN];
  if (inet_ntop(family == 4 ? AF_INET : AF_INET6, ip, host, sizeof host) == NULL) {
    return -errno;
  }
  const char *fmt_open = family == 4 ? "" : "[";
  const char *fmt_close = family == 4 ? "" : "]";
  char *out = buf;
  out = stpcpy(out, fmt_open);
  out = stpcpy(out, host);
  out = stpcpy(out, fmt_close);
  *out++ = ':';
  char digits[6];
  int n = 0;
  do {
    digits[n++] = (char)('0' + port % 10);
    port /= 10;
  } while (port != 0);
  while (n > 0) {
    *out++ = digits[--n];
  }
  return (int)(out - buf);
}

/// Defined below; `shiba_rt_tcp_accept_timeout` waits for it first.
int shiba_rt_tcp_accept(int fd, uint8_t *family, uint8_t *ip, uint16_t *port);

/// Resolve the name `host` (no port, no brackets) and write up to `max`
/// addresses into `out`, each as a family byte, 16 address bytes and a 16-bit
/// port. Returns the count, or `-errno`.
int shiba_rt_lookup_host(const char *host, size_t len, uint16_t port, uint8_t *out,
                         int max) {
  char name[512];
  if (len == 0 || len >= sizeof name || memchr(host, 0, len) != NULL) {
    return -EINVAL;
  }
  memcpy(name, host, len);
  name[len] = 0;
  struct addrinfo *list;
  int err = lookup(name, NULL, SOCK_STREAM, 0, AF_UNSPEC, &list);
  if (err < 0) {
    return err;
  }
  int count = 0;
  for (struct addrinfo *at = list; at != NULL && count < max; at = at->ai_next) {
    uint8_t *slot = out + (size_t)count * 20;
    uint8_t family = 0;
    uint8_t raw[16];
    uint16_t ignored = 0;
    if (store(at->ai_addr, &family, raw, &ignored) != 0) {
      continue;
    }
    slot[0] = family;
    memcpy(slot + 1, raw, 16);
    memcpy(slot + 18, &port, 2);
    count++;
  }
  freeaddrinfo(list);
  return count;
}

/// Connect to the address `family` (4 or 6), 16 bytes `ip` and `port`,
/// giving up after `timeout_ms`: the descriptor, or `-errno` (`-ETIMEDOUT`
/// when the wait ran out).
int shiba_rt_tcp_connect_timeout(uint8_t family, const uint8_t *ip, uint16_t port,
                                 int timeout_ms) {
  struct sockaddr_storage ss;
  socklen_t sslen = load(&ss, family, ip, port);
  int fd = open_socket(ss.ss_family, SOCK_STREAM);
  if (fd < 0) {
    return fd;
  }
  int err = 0;
  int flags = fcntl(fd, F_GETFL, 0);
  fcntl(fd, F_SETFL, flags | O_NONBLOCK);
  int rc = connect(fd, (struct sockaddr *)&ss, sslen);
  if (rc != 0 && errno != EINPROGRESS) {
    err = -errno;
  } else if (rc != 0) {
    struct pollfd waiting = {.fd = fd, .events = POLLOUT};
    int ready;
    SHIBA_BLOCKING(do {
      ready = poll(&waiting, 1, timeout_ms);
    } while (ready < 0 && errno == EINTR));
    if (ready == 0) {
      err = -ETIMEDOUT;
    } else if (ready < 0) {
      err = -errno;
    } else {
      int so = 0;
      socklen_t slen = sizeof so;
      if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &so, &slen) != 0 || so != 0) {
        err = so != 0 ? -so : -errno;
      }
    }
  }
  if (err != 0) {
    close(fd);
    return err;
  }
  fcntl(fd, F_SETFL, flags);
  return fd;
}

/// Start a non-blocking connect to the numeric address: the fd (connected
/// or connecting), or `-errno`.
int shiba_rt_tcp_connect_start(uint8_t family, const uint8_t *ip, uint16_t port) {
  struct sockaddr_storage ss;
  socklen_t sslen = load(&ss, family, ip, port);
  int fd = open_socket(ss.ss_family, SOCK_STREAM);
  if (fd < 0) {
    return fd;
  }
  int flags = fcntl(fd, F_GETFL, 0);
  fcntl(fd, F_SETFL, flags | O_NONBLOCK);
  if (connect(fd, (struct sockaddr *)&ss, sslen) != 0 && errno != EINPROGRESS) {
    int err = -errno;
    close(fd);
    return err;
  }
  return fd;
}

/// Wait up to `timeout_ms` (-1: forever) for the connect on `fd`, then make
/// it blocking: 0, `-ETIMEDOUT`, `-ECONNABORTED` when it was shut down while
/// connecting, or the connect's `-errno`.
int shiba_rt_tcp_connect_finish(int fd, int timeout_ms) {
  struct pollfd waiting = {.fd = fd, .events = POLLOUT};
  int ready;
  SHIBA_BLOCKING(do {
    ready = poll(&waiting, 1, timeout_ms);
  } while (ready < 0 && errno == EINTR));
  if (ready == 0) {
    return -ETIMEDOUT;
  }
  if (ready < 0) {
    return -errno;
  }
  int so = 0;
  socklen_t slen = sizeof so;
  if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &so, &slen) != 0) {
    return -errno;
  }
  if (so != 0) {
    return -so;
  }
  // A shutdown while connecting wakes poll with no error (macOS): no peer.
  struct sockaddr_storage peer;
  socklen_t plen = sizeof peer;
  if (getpeername(fd, (struct sockaddr *)&peer, &plen) != 0) {
    return -ECONNABORTED;
  }
  int flags = fcntl(fd, F_GETFL, 0);
  fcntl(fd, F_SETFL, flags & ~O_NONBLOCK);
  return 0;
}

/// Turn `TCP_NODELAY` on or off. Returns 0, or `-errno`.
int shiba_rt_net_set_nodelay(int fd, int on) {
  int value = on ? 1 : 0;
  return setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &value, sizeof value) == 0 ? 0
                                                                            : -errno;
}

/// Whether `TCP_NODELAY` is on: 1 or 0, or `-errno`.
int shiba_rt_net_nodelay(int fd) {
  int value = 0;
  socklen_t size = sizeof value;
  if (getsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &value, &size) != 0) {
    return -errno;
  }
  return value != 0 ? 1 : 0;
}

/// Read up to `len` bytes from `fd` without taking them: the count, or
/// `-errno`.
intptr_t shiba_rt_net_peek(int fd, uint8_t *buf, size_t len) {
  ssize_t n;
  SHIBA_BLOCKING(do {
    n = recv(fd, buf, len, MSG_PEEK);
  } while (n < 0 && errno == EINTR));
  return n < 0 ? -errno : n;
}

/// A second descriptor for the same socket, or `-errno`.
int shiba_rt_net_dup(int fd) {
  int copy = fcntl(fd, F_DUPFD_CLOEXEC, 0);
  return copy < 0 ? -errno : copy;
}

/// Accept a connection on `fd` if one arrives within `timeout_ms` (-1 waits
/// forever) into `*accepted`: 1 accepted, 0 when the wait ran out, or `-errno`.
int shiba_rt_tcp_accept_timeout(int fd, int timeout_ms, int *accepted, uint8_t *family,
                                uint8_t *ip, uint16_t *port) {
  struct pollfd waiting;
  waiting.fd = fd;
  waiting.events = POLLIN;
  waiting.revents = 0;
  int rc;
  SHIBA_BLOCKING(do {
    rc = poll(&waiting, 1, timeout_ms);
  } while (rc < 0 && errno == EINTR));
  if (rc < 0) {
    return -errno;
  }
  if (rc == 0) {
    return 0;
  }
  int client = shiba_rt_tcp_accept(fd, family, ip, port);
  if (client < 0) {
    return client;
  }
  *accepted = client;
  return 1;
}

/// Join the IPv4 multicast group `group` on `interface`. Returns 0, or
/// `-errno`.
int shiba_rt_udp_join_multicast(int fd, const uint8_t *group,
                                const uint8_t *interface) {
  struct ip_mreq request;
  memset(&request, 0, sizeof request);
  memcpy(&request.imr_multiaddr, group, 4);
  memcpy(&request.imr_interface, interface, 4);
  return setsockopt(fd, IPPROTO_IP, IP_ADD_MEMBERSHIP, &request, sizeof request) == 0
             ? 0
             : -errno;
}

/// Turn `SO_BROADCAST` on or off. Returns 0, or `-errno`.
int shiba_rt_udp_set_broadcast(int fd, int on) {
  int value = on ? 1 : 0;
  return setsockopt(fd, SOL_SOCKET, SO_BROADCAST, &value, sizeof value) == 0 ? 0
                                                                             : -errno;
}

/// Turn `IP_MULTICAST_LOOP` on or off. Returns 0, or `-errno`.
int shiba_rt_udp_set_multicast_loop(int fd, int on) {
  unsigned char value = on ? 1 : 0;
  return setsockopt(fd, IPPROTO_IP, IP_MULTICAST_LOOP, &value, sizeof value) == 0
             ? 0
             : -errno;
}

/// The kind index `std::io::Error::from_net_code` maps the negative `code` to.
int shiba_rt_net_error_kind(int code) {
  if (-code >= SHIBA_NET_ELOOKUP) {
    return 15;
  }
  switch (-code) {
  case ENOENT:
    return 0;
  case EACCES:
  case EPERM:
    return 1;
  case EEXIST:
    return 2;
  case ECONNREFUSED:
    return 4;
  case ECONNRESET:
    return 5;
  case ECONNABORTED:
    return 6;
  case ENOTCONN:
    return 7;
  case EADDRINUSE:
    return 8;
  case EADDRNOTAVAIL:
    return 9;
  case EPIPE:
    return 10;
#if EAGAIN != EWOULDBLOCK
  case EWOULDBLOCK:
#endif
  case EAGAIN:
    return 11;
  case EINVAL:
    return 12;
  case ETIMEDOUT:
    return 13;
  case EINTR:
    return 14;
  case SHIBA_NET_ELOOKUP:
    return 15;
  case EHOSTUNREACH:
    return 26;
  case ENETUNREACH:
    return 27;
  case ENETDOWN:
    return 28;
  default:
    return 3;
  }
}

/// Bind a listening TCP socket to `addr`, returning its fd.
int shiba_rt_tcp_bind(const char *addr, size_t len) {
  struct addrinfo *list;
  int err = resolve(addr, len, SOCK_STREAM, AI_PASSIVE, AF_UNSPEC, &list);
  if (err < 0) {
    return err;
  }
  err = -EADDRNOTAVAIL;
  for (struct addrinfo *ai = list; ai != NULL; ai = ai->ai_next) {
    int fd = open_socket(ai->ai_family, SOCK_STREAM);
    if (fd < 0) {
      err = fd;
      continue;
    }
    int one = 1;
    if (setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one) == 0 &&
        bind(fd, ai->ai_addr, ai->ai_addrlen) == 0 && listen(fd, 128) == 0) {
      freeaddrinfo(list);
      return fd;
    }
    err = -errno;
    close(fd);
  }
  freeaddrinfo(list);
  return err;
}

/// Connect a TCP socket to `addr`, trying each address it resolves to.
int shiba_rt_tcp_connect(const char *addr, size_t len) {
  struct addrinfo *list;
  int err = resolve(addr, len, SOCK_STREAM, 0, AF_UNSPEC, &list);
  if (err < 0) {
    return err;
  }
  err = -EADDRNOTAVAIL;
  for (struct addrinfo *ai = list; ai != NULL; ai = ai->ai_next) {
    int fd = open_socket(ai->ai_family, SOCK_STREAM);
    if (fd < 0) {
      err = fd;
      continue;
    }
    int rc = connect(fd, ai->ai_addr, ai->ai_addrlen);
    if (rc < 0 && errno == EINTR) {
      // The connect continues in the background; wait for its outcome.
      struct pollfd p = {.fd = fd, .events = POLLOUT};
      SHIBA_BLOCKING(while ((rc = poll(&p, 1, -1)) < 0 && errno == EINTR) {});
      if (rc > 0) {
        int so = 0;
        socklen_t slen = sizeof so;
        rc = getsockopt(fd, SOL_SOCKET, SO_ERROR, &so, &slen);
        if (rc == 0 && so != 0) {
          errno = so;
          rc = -1;
        }
      }
    }
    if (rc == 0) {
      freeaddrinfo(list);
      return fd;
    }
    err = -errno;
    close(fd);
  }
  freeaddrinfo(list);
  return err;
}

/// Accept a connection on `fd`, storing the peer's address.
int shiba_rt_tcp_accept(int fd, uint8_t *family, uint8_t *ip, uint16_t *port) {
  struct sockaddr_storage peer;
  socklen_t plen;
  int conn;
  uint64_t io = shiba_rt_io_begin();
  do {
    plen = sizeof peer;
#ifdef __linux__
    conn = accept4(fd, (struct sockaddr *)&peer, &plen, SOCK_CLOEXEC);
#else
    conn = accept(fd, (struct sockaddr *)&peer, &plen);
#endif
  } while (conn < 0 && (errno == EINTR || errno == ECONNABORTED));
  shiba_rt_io_end(io);
  if (conn < 0) {
    return -errno;
  }
#ifdef __linux__
  int err = 0;
#else
  int err = prepare(conn, 1);
#endif
  if (err == 0) {
    err = store((struct sockaddr *)&peer, family, ip, port);
  }
  if (err < 0) {
    close(conn);
    return err;
  }
  return conn;
}

/// The local (`peer == 0`) or remote address of the socket `fd`.
int shiba_rt_net_addr(int fd, int peer, uint8_t *family, uint8_t *ip, uint16_t *port) {
  struct sockaddr_storage ss;
  socklen_t len = sizeof ss;
  int rc = peer ? getpeername(fd, (struct sockaddr *)&ss, &len)
                : getsockname(fd, (struct sockaddr *)&ss, &len);
  if (rc < 0) {
    return -errno;
  }
  return store((struct sockaddr *)&ss, family, ip, port);
}

/// Receive up to `len` bytes from `fd`; 0 at end of stream.
intptr_t shiba_rt_net_recv(int fd, uint8_t *buf, size_t len) {
  // Linux waits for data even when asked for none.
  if (len == 0) {
    return 0;
  }
  ssize_t n;
  do {
    SHIBA_BLOCKING(n = recv(fd, buf, len, 0));
  } while (n < 0 && errno == EINTR);
  return n < 0 ? -errno : n;
}

/// Send up to `len` bytes to `fd`; a closed peer is `-EPIPE`, not SIGPIPE.
intptr_t shiba_rt_net_send(int fd, const uint8_t *buf, size_t len) {
  ssize_t n;
  do {
    SHIBA_BLOCKING(n = send(fd, buf, len, SHIBA_SEND_FLAGS));
  } while (n < 0 && errno == EINTR);
  return n < 0 ? -errno : n;
}

/// Shut down reading (0), writing (1) or both (2) on `fd`.
int shiba_rt_net_shutdown(int fd, int how) {
  int mode = how == 0 ? SHUT_RD : how == 1 ? SHUT_WR : SHUT_RDWR;
  return shutdown(fd, mode) < 0 ? -errno : 0;
}

/// Close `fd`.
void shiba_rt_net_close(int fd) {
  close(fd);
}

/// Set the receive (`which == 0`) or send timeout of `fd`; zero clears it.
int shiba_rt_net_set_timeout(int fd, int which, uint64_t secs, uint32_t nanos) {
  struct timeval tv;
  tv.tv_sec = secs > (uint64_t)INT32_MAX ? INT32_MAX : (time_t)secs;
  tv.tv_usec = (suseconds_t)(nanos / 1000);
  if (tv.tv_sec == 0 && tv.tv_usec == 0 && nanos != 0) {
    tv.tv_usec = 1;
  }
  int opt = which == 0 ? SO_RCVTIMEO : SO_SNDTIMEO;
  return setsockopt(fd, SOL_SOCKET, opt, &tv, sizeof tv) < 0 ? -errno : 0;
}

/// Turn `O_NONBLOCK` on (`on != 0`) or off for `fd`.
int shiba_rt_net_set_nonblocking(int fd, int on) {
  int flags = fcntl(fd, F_GETFL);
  if (flags < 0) {
    return -errno;
  }
  flags = on ? flags | O_NONBLOCK : flags & ~O_NONBLOCK;
  return fcntl(fd, F_SETFL, flags) < 0 ? -errno : 0;
}

/// Bind a UDP socket to `addr`, returning its fd.
int shiba_rt_udp_bind(const char *addr, size_t len) {
  struct addrinfo *list;
  int err = resolve(addr, len, SOCK_DGRAM, AI_PASSIVE, AF_UNSPEC, &list);
  if (err < 0) {
    return err;
  }
  err = -EADDRNOTAVAIL;
  for (struct addrinfo *ai = list; ai != NULL; ai = ai->ai_next) {
    int fd = open_socket(ai->ai_family, SOCK_DGRAM);
    if (fd < 0) {
      err = fd;
      continue;
    }
    if (bind(fd, ai->ai_addr, ai->ai_addrlen) == 0) {
      freeaddrinfo(list);
      return fd;
    }
    err = -errno;
    close(fd);
  }
  freeaddrinfo(list);
  return err;
}

/// Fix the peer of the UDP socket `fd`. Returns 0, or `-errno`.
int shiba_rt_udp_connect(int fd, uint8_t family, const uint8_t *ip, uint16_t port) {
  struct sockaddr_storage ss;
  socklen_t slen = load(&ss, family, ip, port);
  return connect(fd, (struct sockaddr *)&ss, slen) < 0 ? -errno : 0;
}

/// Send `len` bytes from `fd` to the address `family`/`ip`/`port`.
intptr_t shiba_rt_udp_send_to(int fd, const uint8_t *buf, size_t len, uint8_t family,
                              const uint8_t *ip, uint16_t port) {
  struct sockaddr_storage ss;
  socklen_t slen = load(&ss, family, ip, port);
  ssize_t n;
  do {
    SHIBA_BLOCKING(n = sendto(fd, buf, len, SHIBA_SEND_FLAGS,
                              (struct sockaddr *)&ss, slen));
  } while (n < 0 && errno == EINTR);
  return n < 0 ? -errno : n;
}

/// Send `len` bytes from `fd` to `addr`, resolved in the socket's family.
intptr_t shiba_rt_udp_send_to_str(int fd, const uint8_t *buf, size_t len, const char *addr,
                                  size_t addr_len) {
  struct sockaddr_storage local;
  socklen_t llen = sizeof local;
  if (getsockname(fd, (struct sockaddr *)&local, &llen) < 0) {
    return -errno;
  }
  struct addrinfo *list;
  int err = resolve(addr, addr_len, SOCK_DGRAM, 0, local.ss_family, &list);
  if (err < 0) {
    return err;
  }
  ssize_t n;
  do {
    SHIBA_BLOCKING(n = sendto(fd, buf, len, SHIBA_SEND_FLAGS, list->ai_addr,
                              list->ai_addrlen));
  } while (n < 0 && errno == EINTR);
  intptr_t result = n < 0 ? -errno : n;
  freeaddrinfo(list);
  return result;
}

/// Receive one datagram of up to `len` bytes, storing its sender.
intptr_t shiba_rt_udp_recv_from(int fd, uint8_t *buf, size_t len, uint8_t *family, uint8_t *ip,
                                uint16_t *port) {
  struct sockaddr_storage from;
  socklen_t flen;
  ssize_t n;
  do {
    flen = sizeof from;
    SHIBA_BLOCKING(n = recvfrom(fd, buf, len, 0, (struct sockaddr *)&from,
                                &flen));
  } while (n < 0 && errno == EINTR);
  if (n < 0) {
    return -errno;
  }
  int err = store((struct sockaddr *)&from, family, ip, port);
  return err < 0 ? err : n;
}

#if defined(__linux__)
#include <sys/sendfile.h>
#elif defined(__APPLE__)
#include <sys/uio.h>
#endif

/// Wait until `fd` can be written when it is non-blocking; 0, or `-EAGAIN`
/// when it is blocking, which is its send timeout running out.
static int send_file_wait(int fd) {
  int flags = fcntl(fd, F_GETFL);
  if (flags < 0 || !(flags & O_NONBLOCK)) {
    return -EAGAIN;
  }
  struct pollfd p = {.fd = fd, .events = POLLOUT};
  int rc;
  SHIBA_BLOCKING(while ((rc = poll(&p, 1, -1)) < 0 && errno == EINTR) {});
  return rc < 0 ? -errno : 0;
}

/// Send `len` bytes of the file `file` from `offset` on the socket `sock`,
/// or as many as the file has, without copying them through the program
/// where the OS can (`sendfile`). Returns how many were sent, or `-errno`.
int64_t shiba_rt_net_send_file(int sock, int file, int64_t offset, uint64_t len) {
  uint64_t sent = 0;
  int copy = 0;
#if defined(__APPLE__)
  while (sent < len) {
    uint64_t left = len - sent;
    off_t step = left > ((uint64_t)1 << 30) ? (off_t)1 << 30 : (off_t)left;
    int rc = sendfile(file, sock, (off_t)(offset + (int64_t)sent), &step, NULL, 0);
    sent += (uint64_t)step;
    if (rc == 0) {
      if (step == 0) {
        return (int64_t)sent;
      }
      continue;
    }
    if (errno == EINTR) {
      continue;
    }
    if (errno == EAGAIN) {
      int waited = send_file_wait(sock);
      if (waited < 0) {
        return waited;
      }
      continue;
    }
    if (sent == 0 && (errno == ENOTSUP || errno == EOPNOTSUPP || errno == EINVAL ||
                      errno == ENOTSOCK)) {
      copy = 1;
      break;
    }
    return -errno;
  }
#elif defined(__linux__)
  while (sent < len) {
    uint64_t left = len - sent;
    size_t step = left > 0x7ffff000u ? 0x7ffff000u : (size_t)left;
    off_t at = (off_t)(offset + (int64_t)sent);
    ssize_t n = sendfile(sock, file, &at, step);
    if (n > 0) {
      sent += (uint64_t)n;
      continue;
    }
    if (n == 0) {
      return (int64_t)sent;
    }
    if (errno == EINTR) {
      continue;
    }
    if (errno == EAGAIN) {
      int waited = send_file_wait(sock);
      if (waited < 0) {
        return waited;
      }
      continue;
    }
    if (sent == 0 && (errno == EINVAL || errno == ENOSYS)) {
      copy = 1;
      break;
    }
    return -errno;
  }
#else
  copy = 1;
#endif
  if (!copy) {
    return (int64_t)sent;
  }
  // A file `sendfile` will not take (a pipe, some filesystems): read, send.
  char *buffer = malloc(65536);
  if (buffer == NULL) {
    return -ENOMEM;
  }
  int64_t code = 0;
  while (sent < len) {
    uint64_t left = len - sent;
    ssize_t got = pread(file, buffer, left > 65536 ? 65536 : (size_t)left,
                        (off_t)(offset + (int64_t)sent));
    if (got < 0) {
      if (errno == EINTR) {
        continue;
      }
      code = -errno;
      break;
    }
    if (got == 0) {
      break;
    }
    ssize_t put = 0;
    while (put < got) {
      ssize_t n;
      SHIBA_BLOCKING(n = send(sock, buffer + put, (size_t)(got - put),
                              SHIBA_SEND_FLAGS));
      if (n >= 0) {
        put += n;
        continue;
      }
      if (errno == EINTR) {
        continue;
      }
      if (errno == EAGAIN || errno == EWOULDBLOCK) {
        int waited = send_file_wait(sock);
        if (waited == 0) {
          continue;
        }
        code = waited;
        break;
      }
      code = -errno;
      break;
    }
    if (code != 0) {
      break;
    }
    sent += (uint64_t)got;
  }
  free(buffer);
  return code != 0 ? code : (int64_t)sent;
}

// The `std::net::Server` worker this thread is, for `std::net::detach`.
static __thread void *net_worker = NULL;

void *shiba_rt_net_worker(void) { return net_worker; }

void shiba_rt_net_set_worker(void *worker) { net_worker = worker; }

// Readiness (`std::net::Poller`): one descriptor that says which of many
// are ready, level-triggered. `epoll` on Linux, `kqueue` on macOS and the
// BSDs, `-ENOSYS` elsewhere.
#if defined(__linux__)
#include <sys/epoll.h>
#define SHIBA_POLL_EPOLL 1
#elif defined(__APPLE__) || defined(__FreeBSD__) || defined(__OpenBSD__) || \
    defined(__DragonFly__)
#include <sys/event.h>
#define SHIBA_POLL_KQUEUE 1
#endif

// The most events one wait hands back.
#define SHIBA_POLL_BATCH 256

/// A new poller, close-on-exec.
int shiba_rt_poll_new(void) {
#if defined(SHIBA_POLL_EPOLL)
  int fd = epoll_create1(EPOLL_CLOEXEC);
  return fd < 0 ? -errno : fd;
#elif defined(SHIBA_POLL_KQUEUE)
  shiba_rt_fd_lock();
  int fd = kqueue();
  if (fd < 0) {
    int err = -errno;
    shiba_rt_fd_unlock();
    return err;
  }
  if (fcntl(fd, F_SETFD, FD_CLOEXEC) < 0) {
    int err = -errno;
    shiba_rt_fd_unlock();
    close(fd);
    return err;
  }
  shiba_rt_fd_unlock();
  return fd;
#else
  return -ENOSYS;
#endif
}

/// Watch `fd` (`op` 0), change what is watched for it (1), or stop (2).
/// `interest` is 1 for readable, 2 for writable, 3 for both; `token` comes
/// back with each event. With 4 added the descriptor is reported once, to one
/// waiter, and then not again until it is changed (op 1). Stopping a
/// descriptor that is not watched succeeds.
int shiba_rt_poll_ctl(int poller, int fd, int op, int interest, uint64_t token) {
#if defined(SHIBA_POLL_EPOLL)
  struct epoll_event event;
  memset(&event, 0, sizeof event);
  if (interest & 1) {
    event.events |= EPOLLIN | EPOLLRDHUP;
  }
  if (interest & 2) {
    event.events |= EPOLLOUT;
  }
  if (interest & 4) {
    event.events |= EPOLLONESHOT;
  }
  event.data.u64 = token;
  int what = op == 0 ? EPOLL_CTL_ADD : op == 1 ? EPOLL_CTL_MOD : EPOLL_CTL_DEL;
  if (epoll_ctl(poller, what, fd, &event) < 0) {
    return op == 2 && errno == ENOENT ? 0 : -errno;
  }
  return 0;
#elif defined(SHIBA_POLL_KQUEUE)
  // One filter per direction. A direction that is not wanted is deleted, and
  // deleting a filter that was never added (`ENOENT`) is not an error.
  int want = op == 2 ? 0 : interest;
  // A one-shot filter is deleted as it is delivered; changing it adds it back.
  int add = EV_ADD | ((want & 4) ? EV_ONESHOT : 0);
  struct kevent changes[2];
  struct kevent results[2];
  EV_SET(&changes[0], fd, EVFILT_READ, ((want & 1) ? add : EV_DELETE) | EV_RECEIPT, 0, 0,
         (void *)(uintptr_t)token);
  EV_SET(&changes[1], fd, EVFILT_WRITE, ((want & 2) ? add : EV_DELETE) | EV_RECEIPT, 0, 0,
         (void *)(uintptr_t)token);
  int n;
  do {
    SHIBA_BLOCKING(n = kevent(poller, changes, 2, results, 2, NULL));
  } while (n < 0 && errno == EINTR);
  if (n < 0) {
    return -errno;
  }
  for (int i = 0; i < n; i++) {
    if ((results[i].flags & EV_ERROR) && results[i].data != 0 && results[i].data != ENOENT) {
      return -(int)results[i].data;
    }
  }
  return 0;
#else
  (void)poller, (void)fd, (void)op, (void)interest, (void)token;
  return -ENOSYS;
#endif
}

/// Wait up to `timeout_ms` (forever when negative) for events, at most
/// `capacity` of them. Each is a token and its flags: 1 readable, 2 writable,
/// 4 the peer closed, 8 an error is pending. Returns how many.
int shiba_rt_poll_wait(int poller, uint64_t *tokens, uint8_t *flags, int capacity,
                       int timeout_ms) {
  if (capacity > SHIBA_POLL_BATCH) {
    capacity = SHIBA_POLL_BATCH;
  }
  if (capacity <= 0) {
    return 0;
  }
#if defined(SHIBA_POLL_EPOLL)
  struct epoll_event events[SHIBA_POLL_BATCH];
  int n;
  do {
    SHIBA_BLOCKING(n = epoll_wait(poller, events, capacity,
                                  timeout_ms < 0 ? -1 : timeout_ms));
  } while (n < 0 && errno == EINTR);
  if (n < 0) {
    return -errno;
  }
  for (int i = 0; i < n; i++) {
    uint32_t got = events[i].events;
    tokens[i] = events[i].data.u64;
    flags[i] = (uint8_t)(((got & EPOLLIN) ? 1 : 0) | ((got & EPOLLOUT) ? 2 : 0) |
                         ((got & (EPOLLHUP | EPOLLRDHUP)) ? 4 : 0) | ((got & EPOLLERR) ? 8 : 0));
  }
  return n;
#elif defined(SHIBA_POLL_KQUEUE)
  struct kevent events[SHIBA_POLL_BATCH];
  struct timespec limit;
  struct timespec *wait = NULL;
  if (timeout_ms >= 0) {
    limit.tv_sec = timeout_ms / 1000;
    limit.tv_nsec = (long)(timeout_ms % 1000) * 1000000L;
    wait = &limit;
  }
  int n;
  do {
    SHIBA_BLOCKING(n = kevent(poller, NULL, 0, events, capacity, wait));
  } while (n < 0 && errno == EINTR);
  if (n < 0) {
    return -errno;
  }
  for (int i = 0; i < n; i++) {
    tokens[i] = (uint64_t)(uintptr_t)events[i].udata;
    flags[i] = (uint8_t)((events[i].filter == EVFILT_READ ? 1 : 0) |
                         (events[i].filter == EVFILT_WRITE ? 2 : 0) |
                         ((events[i].flags & EV_EOF) ? 4 : 0) |
                         ((events[i].flags & EV_ERROR) ? 8 : 0));
  }
  return n;
#else
  (void)poller, (void)tokens, (void)flags, (void)timeout_ms;
  return -ENOSYS;
#endif
}

/// A pipe for waking a poller: `fds[0]` to watch, `fds[1]` to write to.
/// Both ends are non-blocking and close-on-exec.
int shiba_rt_poll_pipe(int *fds) {
#if defined(__linux__)
  if (pipe2(fds, O_CLOEXEC | O_NONBLOCK) < 0) {
    return -errno;
  }
  return 0;
#else
  // No `pipe2`: the fork lock keeps a spawn out of the `pipe`/`fcntl` gap.
  shiba_rt_fd_lock();
  if (pipe(fds) < 0) {
    int err = -errno;
    shiba_rt_fd_unlock();
    return err;
  }
  for (int i = 0; i < 2; i++) {
    int flags = fcntl(fds[i], F_GETFL);
    if (flags < 0 || fcntl(fds[i], F_SETFL, flags | O_NONBLOCK) < 0 ||
        fcntl(fds[i], F_SETFD, FD_CLOEXEC) < 0) {
      int err = -errno;
      shiba_rt_fd_unlock();
      close(fds[0]);
      close(fds[1]);
      return err;
    }
  }
  shiba_rt_fd_unlock();
  return 0;
#endif
}

/// Make the pipe's read end readable. A pipe that is already full is awake.
int shiba_rt_poll_wake(int fd) {
  uint8_t byte = 1;
  ssize_t n;
  do {
    n = write(fd, &byte, 1);
  } while (n < 0 && errno == EINTR);
  return n < 0 && errno != EAGAIN && errno != EWOULDBLOCK ? -errno : 0;
}

/// Take every pending wake out of the pipe's read end.
int shiba_rt_poll_drain(int fd) {
  uint8_t sink[64];
  for (;;) {
    ssize_t n = read(fd, sink, sizeof sink);
    if (n > 0) {
      continue;
    }
    if (n < 0 && errno == EINTR) {
      continue;
    }
    return n < 0 && errno != EAGAIN && errno != EWOULDBLOCK ? -errno : 0;
  }
}

#else

// WASI preview 1 has no sockets: every entry point panics with `P0007`.

#include <stddef.h>
#include <stdint.h>

_Noreturn void shiba_rt_panic(const char *code, const char *message,
                              size_t message_len, const char *file,
                              size_t file_len, uint32_t line);

static _Noreturn void unsupported(void) {
  static const char message[] = "networking is not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", message, sizeof message - 1, "", 0, 0);
}

int shiba_rt_net_parse(const char *text, size_t len, uint8_t *family, uint8_t *ip,
                       uint16_t *port) {
  unsupported();
}
int shiba_rt_net_format(uint8_t family, const uint8_t *ip, uint16_t port, char *buf) {
  unsupported();
}
int shiba_rt_net_error_kind(int code) { unsupported(); }
int shiba_rt_gai_text(int code, char *out, int cap) { unsupported(); }
int shiba_rt_tcp_bind(const char *addr, size_t len) { unsupported(); }
int shiba_rt_tcp_connect(const char *addr, size_t len) { unsupported(); }
int shiba_rt_tcp_accept(int fd, uint8_t *family, uint8_t *ip, uint16_t *port) {
  unsupported();
}
int shiba_rt_net_addr(int fd, int peer, uint8_t *family, uint8_t *ip, uint16_t *port) {
  unsupported();
}
intptr_t shiba_rt_net_recv(int fd, uint8_t *buf, size_t len) { unsupported(); }
intptr_t shiba_rt_net_send(int fd, const uint8_t *buf, size_t len) { unsupported(); }
int shiba_rt_net_shutdown(int fd, int how) { unsupported(); }
void shiba_rt_net_close(int fd) { unsupported(); }
int shiba_rt_net_set_timeout(int fd, int which, uint64_t secs, uint32_t nanos) {
  unsupported();
}
int shiba_rt_net_set_nonblocking(int fd, int on) { unsupported(); }
int shiba_rt_udp_bind(const char *addr, size_t len) { unsupported(); }
intptr_t shiba_rt_udp_send_to(int fd, const uint8_t *buf, size_t len, uint8_t family,
                              const uint8_t *ip, uint16_t port) {
  unsupported();
}
intptr_t shiba_rt_udp_send_to_str(int fd, const uint8_t *buf, size_t len, const char *addr,
                                  size_t addr_len) {
  unsupported();
}
intptr_t shiba_rt_udp_recv_from(int fd, uint8_t *buf, size_t len, uint8_t *family, uint8_t *ip,
                                uint16_t *port) {
  unsupported();
}
int shiba_rt_lookup_host(const char *host, size_t len, uint16_t port, uint8_t *out,
                         int max) {
  unsupported();
}
int shiba_rt_tcp_connect_timeout(uint8_t family, const uint8_t *ip, uint16_t port,
                                 int timeout_ms) {
  unsupported();
}
int shiba_rt_tcp_connect_start(uint8_t family, const uint8_t *ip, uint16_t port) {
  unsupported();
}
int shiba_rt_tcp_connect_finish(int fd, int timeout_ms) { unsupported(); }
int shiba_rt_net_set_nodelay(int fd, int on) { unsupported(); }
int shiba_rt_net_nodelay(int fd) { unsupported(); }
intptr_t shiba_rt_net_peek(int fd, uint8_t *buf, size_t len) { unsupported(); }
int shiba_rt_net_dup(int fd) { unsupported(); }
int shiba_rt_tcp_accept_timeout(int fd, int timeout_ms, int *accepted, uint8_t *family,
                                uint8_t *ip, uint16_t *port) {
  unsupported();
}
int shiba_rt_udp_join_multicast(int fd, const uint8_t *group, const uint8_t *interface) {
  unsupported();
}
int shiba_rt_udp_set_broadcast(int fd, int on) { unsupported(); }
int shiba_rt_udp_set_multicast_loop(int fd, int on) { unsupported(); }
int64_t shiba_rt_net_send_file(int sock, int file, int64_t offset, uint64_t len) {
  unsupported();
}
void *shiba_rt_net_worker(void) { return NULL; }
void shiba_rt_net_set_worker(void *worker) { (void)worker; }
int shiba_rt_poll_new(void) { unsupported(); }
int shiba_rt_poll_pipe(int *fds) { unsupported(); }
int shiba_rt_poll_wake(int fd) { unsupported(); }
int shiba_rt_poll_drain(int fd) { unsupported(); }
int shiba_rt_poll_ctl(int poller, int fd, int op, int interest, uint64_t token) {
  unsupported();
}
int shiba_rt_poll_wait(int poller, uint64_t *tokens, uint8_t *flags, int capacity,
                       int timeout_ms) {
  unsupported();
}

#endif
