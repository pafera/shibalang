// TCP and UDP sockets for `std::net` on Win32 (docs/windows.md),
// the Winsock counterpart of ../net.c, whose contracts every entry point here
// keeps: a negative errno on failure, a failed name lookup as
// `-(SHIBA_NET_ELOOKUP + index)`.
//
// A socket is passed around as its SOCKET value cast to `int`: Windows keeps
// handle values within 32 bits so they survive that, and they are multiples
// of 4. A poller is an odd `int` (an index into `pollers`), so
// `shiba_rt_net_close` can tell the two apart.
//
// The poller is what mio (tokio) and wepoll use: one I/O completion port, and
// per socket one `IOCTL_AFD_POLL` request on the AFD driver, which completes
// on the port when the socket is ready. A request completes at once when the
// socket is ready already, so submitting it again after each event is
// level-triggered readiness, as epoll's.

#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <winsock2.h>
#include <ws2tcpip.h>
#include <mswsock.h>
#include <windows.h>
#include <winternl.h>

#include <errno.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

// A call that may block outside the virtual clock (thread.c).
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

// win/fd.c: a positional read of a CRT descriptor.
extern intptr_t pread(int fd, void *buffer, size_t len, long long offset);

#define SHIBA_NET_ELOOKUP 100000

// ---- Winsock setup and errors ---------------------------------------------

static INIT_ONCE wsa_once = INIT_ONCE_STATIC_INIT;
static volatile LONG wsa_ready = 0;

static BOOL CALLBACK wsa_start(PINIT_ONCE once, PVOID param, PVOID *context) {
  (void)once, (void)param, (void)context;
  WSADATA data;
  if (WSAStartup(MAKEWORD(2, 2), &data) == 0) {
    InterlockedExchange(&wsa_ready, 1);
  }
  return TRUE;
}

static void wsa(void) {
  if (wsa_ready == 0) {
    InitOnceExecuteOnce(&wsa_once, wsa_start, NULL, NULL);
  }
}

// A Winsock error as the errno ../net.c would have seen.
static int wsa_errno(int error) {
  switch (error) {
  case WSAEINTR:
    return EINTR;
  case WSAEBADF:
  case WSAENOTSOCK:
  case WSA_INVALID_HANDLE:
    return EBADF;
  case WSAEACCES:
    return EACCES;
  case WSAEFAULT:
  case WSAEINVAL:
  case WSA_INVALID_PARAMETER:
  case WSANOTINITIALISED:
    return EINVAL;
  case WSAEMFILE:
    return EMFILE;
  case WSAEWOULDBLOCK:
    return EAGAIN;
  case WSAEINPROGRESS:
    return EINPROGRESS;
  case WSAEALREADY:
    return EALREADY;
  case WSAEMSGSIZE:
    return EMSGSIZE;
  case WSAENOPROTOOPT:
    return ENOPROTOOPT;
  case WSAEPROTONOSUPPORT:
  case WSAESOCKTNOSUPPORT:
  case WSAEPFNOSUPPORT:
  case WSAEAFNOSUPPORT:
    return EAFNOSUPPORT;
  case WSAEOPNOTSUPP:
    return EOPNOTSUPP;
  case WSAEADDRINUSE:
    return EADDRINUSE;
  case WSAEADDRNOTAVAIL:
    return EADDRNOTAVAIL;
  case WSAENETDOWN:
    return ENETDOWN;
  case WSAENETUNREACH:
    return ENETUNREACH;
  case WSAENETRESET:
  case WSAECONNRESET:
  case WSAEDISCON:
    return ECONNRESET;
  case WSAECONNABORTED:
    return ECONNABORTED;
  case WSAENOBUFS:
  case WSA_NOT_ENOUGH_MEMORY:
    return ENOBUFS;
  case WSAEISCONN:
    return EISCONN;
  case WSAENOTCONN:
    return ENOTCONN;
  case WSAESHUTDOWN:
    return EPIPE;
  case WSAETIMEDOUT:
    return ETIMEDOUT;
  case WSAECONNREFUSED:
    return ECONNREFUSED;
  case WSAEHOSTDOWN:
  case WSAEHOSTUNREACH:
    return EHOSTUNREACH;
  case WSA_OPERATION_ABORTED:
    return ECANCELED;
  default:
    return EIO;
  }
}

static int fail(void) { return -wsa_errno(WSAGetLastError()); }

// A data transfer's failure. A blocking socket whose timeout ran out reports
// WSAETIMEDOUT; Unix reports EAGAIN, and std (like Rust's on Unix) reads that
// as `WouldBlock`, so it is EAGAIN here too.
static int io_fail(void) {
  int error = WSAGetLastError();
  return error == WSAETIMEDOUT ? -EAGAIN : -wsa_errno(error);
}

// A send's failure: as `io_fail`, but a connection the peer reset or aborted
// is EPIPE, what a write to a closed peer gives on Unix (std's `BrokenPipe`).
static int send_fail(int error) {
  switch (error) {
  case WSAETIMEDOUT:
    return -EAGAIN;
  case WSAEINTR: // cancelled by `shiba_rt_net_shutdown`
  case WSAECONNRESET:
  case WSAECONNABORTED:
  case WSAESHUTDOWN:
  case WSAENETRESET:
    return -EPIPE;
  default:
    return -wsa_errno(error);
  }
}

#define SOCK(fd) ((SOCKET)(uintptr_t)(unsigned int)(fd))

static int open_socket(int family, int type) {
  wsa();
  SOCKET s = WSASocketW(family, type, 0, NULL, 0, WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
  if (s == INVALID_SOCKET) {
    return fail();
  }
  return (int)s;
}

static int set_blocking(SOCKET s, int blocking) {
  u_long on = blocking ? 0 : 1;
  return ioctlsocket(s, FIONBIO, &on) == 0 ? 0 : fail();
}

// Wait up to `timeout_ms` (-1: forever) for `s` to be readable (`write` 0) or
// writable: 1 ready (or failed: the call that follows says how), 0 timed out.
static int wait_socket(SOCKET s, int write, int timeout_ms) {
  fd_set ready, failed;
  FD_ZERO(&ready);
  FD_ZERO(&failed);
  FD_SET(s, &ready);
  FD_SET(s, &failed);
  struct timeval limit;
  struct timeval *wait = NULL;
  if (timeout_ms >= 0) {
    limit.tv_sec = timeout_ms / 1000;
    limit.tv_usec = (timeout_ms % 1000) * 1000;
    wait = &limit;
  }
  int rc;
  SHIBA_BLOCKING(rc = select(0, write ? NULL : &ready, write ? &ready : NULL, &failed, wait));
  if (rc == SOCKET_ERROR) {
    return fail();
  }
  return rc > 0 ? 1 : 0;
}

// ---- addresses --------------------------------------------------------------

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

// The platform-neutral EAI index ../net.c uses, from a getaddrinfo result.
static int eai_index(int rc) {
  switch (rc) {
  case EAI_AGAIN:
    return 1;
  case EAI_BADFLAGS:
    return 2;
  case EAI_FAMILY:
    return 4;
  case EAI_MEMORY:
    return 5;
  case EAI_NONAME: // EAI_NODATA is the same code here
    return 7;
  case EAI_SERVICE:
    return 8;
  case EAI_SOCKTYPE:
    return 9;
  default:
    return 3;
  }
}

static const char *eai_text(int index) {
  switch (index) {
  case 1:
    return "Temporary failure in name resolution";
  case 2:
    return "Invalid flags";
  case 4:
    return "Address family not supported";
  case 5:
    return "Memory allocation failure";
  case 6:
    return "No address associated with hostname";
  case 7:
    return "No such host is known";
  case 8:
    return "Service not supported for socket type";
  case 9:
    return "Socket type not supported";
  case 10:
    return "System error";
  case 11:
    return "Argument buffer overflow";
  case 12:
    return "Address family for hostname not supported";
  default:
    return "Non-recoverable failure in name resolution";
  }
}

int shiba_rt_gai_text(int code, char *out, int cap) {
  if (out == NULL || cap <= 0) {
    return 0;
  }
  const char *text = eai_text(-code - SHIBA_NET_ELOOKUP);
  size_t len = strlen(text);
  if (len > (size_t)(cap - 1)) {
    len = (size_t)(cap - 1);
  }
  memcpy(out, text, len);
  out[len] = 0;
  return (int)len;
}

static int lookup(const char *host, const char *port, int type, int flags, int family,
                  struct addrinfo **out) {
  wsa();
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
  if (rc == EAI_MEMORY) {
    return -ENOMEM;
  }
  if (rc == EAI_NONAME && (flags & AI_NUMERICHOST)) {
    return -EINVAL;
  }
  return -(SHIBA_NET_ELOOKUP + eai_index(rc));
}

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

static int load(struct sockaddr_storage *ss, uint8_t family, const uint8_t *ip, uint16_t port) {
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

static char *append(char *out, const char *text) {
  size_t len = strlen(text);
  memcpy(out, text, len);
  return out + len;
}

int shiba_rt_net_format(uint8_t family, const uint8_t *ip, uint16_t port, char *buf) {
  char host[INET6_ADDRSTRLEN];
  if (inet_ntop(family == 4 ? AF_INET : AF_INET6, ip, host, sizeof host) == NULL) {
    return fail();
  }
  char *out = buf;
  out = append(out, family == 4 ? "" : "[");
  out = append(out, host);
  out = append(out, family == 4 ? "" : "]");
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

int shiba_rt_lookup_host(const char *host, size_t len, uint16_t port, uint8_t *out, int max) {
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

// ---- TCP --------------------------------------------------------------------

#ifndef SIO_TCP_INITIAL_RTO
#define SIO_TCP_INITIAL_RTO _WSAIOW(IOC_VENDOR, 17)
typedef struct {
  USHORT Rtt;
  UCHAR MaxSynRetransmissions;
} TCP_INITIAL_RTO_PARAMETERS;
#endif
#ifndef TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS
#define TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS ((UCHAR)-2)
#endif
#ifndef TCP_INITIAL_RTO_UNSPECIFIED_RTT
#define TCP_INITIAL_RTO_UNSPECIFIED_RTT ((USHORT)-1)
#endif

// Windows answers a refused connect (an RST) by sending the SYN again, for
// about two seconds, where Unix reports ECONNREFUSED at once. To a loopback
// address nothing is lost in transit, so `s` sends no second SYN there and a
// refusal reads as it does on Unix. Other addresses keep the retries.
static void connect_prepare(SOCKET s, const struct sockaddr *to) {
  int loopback = 0;
  if (to->sa_family == AF_INET) {
    loopback = (ntohl(((const struct sockaddr_in *)to)->sin_addr.s_addr) >> 24) == 127;
  } else if (to->sa_family == AF_INET6) {
    loopback = IN6_IS_ADDR_LOOPBACK(&((const struct sockaddr_in6 *)to)->sin6_addr);
  }
  if (loopback) {
    TCP_INITIAL_RTO_PARAMETERS rto = {TCP_INITIAL_RTO_UNSPECIFIED_RTT,
                                      TCP_INITIAL_RTO_NO_SYN_RETRANSMISSIONS};
    DWORD ignored = 0;
    WSAIoctl(s, SIO_TCP_INITIAL_RTO, &rto, sizeof rto, NULL, 0, &ignored, NULL, NULL);
  }
}

// A `shutdown` of a socket that is still connecting ends the wait in
// `shiba_rt_tcp_connect_finish` with ECONNABORTED. Winsock neither fails that
// shutdown's socket nor wakes `select`, and the shutdown may come through a
// clone (another SOCKET for the same socket), so the two meet here: by the
// local address the connect bound, which every clone shares.
#define ABORTS 64
static SRWLOCK aborts_lock = SRWLOCK_INIT;
static struct sockaddr_storage aborts[ABORTS];
static int abort_count;

static int local_of(SOCKET s, struct sockaddr_storage *out) {
  int len = sizeof *out;
  memset(out, 0, sizeof *out);
  return getsockname(s, (struct sockaddr *)out, &len) == 0 ? 0 : -1;
}

// The port alone: while it connects, a socket may still report `0.0.0.0` or
// already the address it got. IPv4 and IPv6 keep it at the same offset.
static int same_port(const struct sockaddr_storage *a, const struct sockaddr_storage *b) {
  return a->ss_family == b->ss_family &&
         ((const struct sockaddr_in *)a)->sin_port == ((const struct sockaddr_in *)b)->sin_port;
}

// Whether the connect on `s` was aborted; forgets every mark it has.
static int aborted(SOCKET s) {
  struct sockaddr_storage local;
  if (__atomic_load_n(&abort_count, __ATOMIC_RELAXED) == 0 || local_of(s, &local) != 0) {
    return 0;
  }
  int found = 0;
  AcquireSRWLockExclusive(&aborts_lock);
  for (int i = 0; i < abort_count;) {
    if (same_port(&aborts[i], &local)) {
      found = 1;
      memmove(&aborts[i], &aborts[i + 1], (size_t)(--abort_count - i) * sizeof aborts[0]);
    } else {
      i++;
    }
  }
  ReleaseSRWLockExclusive(&aborts_lock);
  return found;
}

// Mark the connect on the socket bound to `local` as aborted. A mark nobody
// came for (a connect that was refused, say) gives way to a newer one.
static void mark_aborted(const struct sockaddr_storage *local) {
  AcquireSRWLockExclusive(&aborts_lock);
  if (abort_count == ABORTS) {
    memmove(&aborts[0], &aborts[1], (size_t)--abort_count * sizeof aborts[0]);
  }
  aborts[abort_count++] = *local;
  ReleaseSRWLockExclusive(&aborts_lock);
}

// The outcome of a non-blocking connect on `s` that `wait_socket` said is
// done: 0, or `-errno`.
static int connect_outcome(SOCKET s) {
  int so = 0;
  int slen = sizeof so;
  if (getsockopt(s, SOL_SOCKET, SO_ERROR, (char *)&so, &slen) != 0) {
    return fail();
  }
  if (so != 0) {
    return -wsa_errno(so);
  }
  struct sockaddr_storage peer;
  int plen = sizeof peer;
  if (getpeername(s, (struct sockaddr *)&peer, &plen) != 0) {
    return -ECONNABORTED;
  }
  return 0;
}

int shiba_rt_tcp_connect_timeout(uint8_t family, const uint8_t *ip, uint16_t port,
                                 int timeout_ms) {
  struct sockaddr_storage ss;
  int sslen = load(&ss, family, ip, port);
  int fd = open_socket(ss.ss_family, SOCK_STREAM);
  if (fd < 0) {
    return fd;
  }
  SOCKET s = SOCK(fd);
  int err = set_blocking(s, 0);
  if (err == 0) {
    connect_prepare(s, (struct sockaddr *)&ss);
  }
  if (err == 0 && connect(s, (struct sockaddr *)&ss, sslen) != 0) {
    if (WSAGetLastError() != WSAEWOULDBLOCK) {
      err = fail();
    } else {
      int ready = wait_socket(s, 1, timeout_ms);
      err = ready < 0 ? ready : ready == 0 ? -ETIMEDOUT : connect_outcome(s);
    }
  }
  if (err == 0) {
    err = set_blocking(s, 1);
  }
  if (err != 0) {
    closesocket(s);
    return err;
  }
  return fd;
}

int shiba_rt_tcp_connect_start(uint8_t family, const uint8_t *ip, uint16_t port) {
  struct sockaddr_storage ss;
  int sslen = load(&ss, family, ip, port);
  int fd = open_socket(ss.ss_family, SOCK_STREAM);
  if (fd < 0) {
    return fd;
  }
  SOCKET s = SOCK(fd);
  int err = set_blocking(s, 0);
  connect_prepare(s, (struct sockaddr *)&ss);
  if (err == 0 && connect(s, (struct sockaddr *)&ss, sslen) != 0 &&
      WSAGetLastError() != WSAEWOULDBLOCK) {
    err = fail();
  }
  if (err != 0) {
    closesocket(s);
    return err;
  }
  // A mark on this port is an earlier connection's.
  aborted(s);
  return fd;
}

int shiba_rt_tcp_connect_finish(int fd, int timeout_ms) {
  SOCKET s = SOCK(fd);
  // In slices, so an abort (`shiba_rt_net_shutdown`) is seen within one.
  ULONGLONG deadline = timeout_ms < 0 ? 0 : GetTickCount64() + (ULONGLONG)timeout_ms;
  for (;;) {
    int slice = 5;
    if (timeout_ms >= 0) {
      ULONGLONG now = GetTickCount64();
      ULONGLONG left = now >= deadline ? 0 : deadline - now;
      slice = left < 5 ? (int)left : 5;
    }
    int ready = wait_socket(s, 1, slice);
    if (aborted(s)) {
      return -ECONNABORTED;
    }
    if (ready < 0) {
      return ready;
    }
    if (ready > 0) {
      break;
    }
    if (timeout_ms >= 0 && GetTickCount64() >= deadline) {
      return -ETIMEDOUT;
    }
  }
  int err = connect_outcome(s);
  return err != 0 ? err : set_blocking(s, 1);
}

int shiba_rt_net_set_nodelay(int fd, int on) {
  BOOL value = on ? TRUE : FALSE;
  return setsockopt(SOCK(fd), IPPROTO_TCP, TCP_NODELAY, (const char *)&value, sizeof value) == 0
             ? 0
             : fail();
}

int shiba_rt_net_nodelay(int fd) {
  BOOL value = FALSE;
  int size = sizeof value;
  if (getsockopt(SOCK(fd), IPPROTO_TCP, TCP_NODELAY, (char *)&value, &size) != 0) {
    return fail();
  }
  return value ? 1 : 0;
}

static int clamp_len(size_t len) { return len > INT_MAX ? INT_MAX : (int)len; }

// One `recv`. A read that `shiba_rt_net_shutdown` ends, from this socket or a
// clone, returns 0, the end of the stream, as on Unix.
static intptr_t receive(int fd, uint8_t *buf, size_t len, int flags) {
  if (len == 0) {
    return 0;
  }
  int n;
  SHIBA_BLOCKING(n = recv(SOCK(fd), (char *)buf, clamp_len(len), flags));
  if (n != SOCKET_ERROR) {
    return n;
  }
  // WSAEINTR: the read was waiting and the shutdown cancelled it.
  // WSAESHUTDOWN: the shutdown came first.
  int error = WSAGetLastError();
  if (error == WSAEINTR || error == WSAESHUTDOWN) {
    return 0;
  }
  // A peer that shut its side down hard reads as the end of the stream on
  // Unix only after the data; Windows says ECONNRESET, which std reports.
  WSASetLastError(error);
  return io_fail();
}

intptr_t shiba_rt_net_peek(int fd, uint8_t *buf, size_t len) {
  return receive(fd, buf, len, MSG_PEEK);
}

int shiba_rt_net_dup(int fd) {
  WSAPROTOCOL_INFOW info;
  if (WSADuplicateSocketW(SOCK(fd), GetCurrentProcessId(), &info) != 0) {
    return fail();
  }
  SOCKET copy = WSASocketW(info.iAddressFamily, info.iSocketType, info.iProtocol, &info, 0,
                           WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
  return copy == INVALID_SOCKET ? fail() : (int)copy;
}

int shiba_rt_tcp_accept(int fd, uint8_t *family, uint8_t *ip, uint16_t *port) {
  struct sockaddr_storage peer;
  int plen;
  SOCKET conn;
  uint64_t io = shiba_rt_io_begin();
  do {
    plen = sizeof peer;
    conn = accept(SOCK(fd), (struct sockaddr *)&peer, &plen);
  } while (conn == INVALID_SOCKET &&
           (WSAGetLastError() == WSAEINTR || WSAGetLastError() == WSAECONNRESET));
  shiba_rt_io_end(io);
  if (conn == INVALID_SOCKET) {
    return io_fail();
  }
  // Accepted sockets inherit the listener's attributes, not its handle flags.
  SetHandleInformation((HANDLE)conn, HANDLE_FLAG_INHERIT, 0);
  int err = store((struct sockaddr *)&peer, family, ip, port);
  if (err < 0) {
    closesocket(conn);
    return err;
  }
  return (int)conn;
}

int shiba_rt_tcp_accept_timeout(int fd, int timeout_ms, int *accepted, uint8_t *family,
                                uint8_t *ip, uint16_t *port) {
  int ready = wait_socket(SOCK(fd), 0, timeout_ms);
  if (ready <= 0) {
    return ready;
  }
  int client = shiba_rt_tcp_accept(fd, family, ip, port);
  if (client < 0) {
    return client;
  }
  *accepted = client;
  return 1;
}

int shiba_rt_udp_join_multicast(int fd, const uint8_t *group, const uint8_t *interface) {
  struct ip_mreq request;
  memset(&request, 0, sizeof request);
  memcpy(&request.imr_multiaddr, group, 4);
  memcpy(&request.imr_interface, interface, 4);
  return setsockopt(SOCK(fd), IPPROTO_IP, IP_ADD_MEMBERSHIP, (const char *)&request,
                    sizeof request) == 0
             ? 0
             : fail();
}

int shiba_rt_udp_set_broadcast(int fd, int on) {
  BOOL value = on ? TRUE : FALSE;
  return setsockopt(SOCK(fd), SOL_SOCKET, SO_BROADCAST, (const char *)&value, sizeof value) == 0
             ? 0
             : fail();
}

int shiba_rt_udp_set_multicast_loop(int fd, int on) {
  DWORD value = on ? 1 : 0;
  return setsockopt(SOCK(fd), IPPROTO_IP, IP_MULTICAST_LOOP, (const char *)&value,
                    sizeof value) == 0
             ? 0
             : fail();
}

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
  case EWOULDBLOCK:
  case EAGAIN:
    return 11;
  case EINVAL:
    return 12;
  case ETIMEDOUT:
    return 13;
  case EINTR:
    return 14;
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
    // No SO_REUSEADDR: on Windows it lets another socket take a bound port
    // (what Rust's `TcpListener::bind` leaves alone too); TIME_WAIT does not
    // block a bind here as it does on Unix.
    if (bind(SOCK(fd), ai->ai_addr, (int)ai->ai_addrlen) == 0 && listen(SOCK(fd), 128) == 0) {
      freeaddrinfo(list);
      return fd;
    }
    err = fail();
    closesocket(SOCK(fd));
  }
  freeaddrinfo(list);
  return err;
}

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
    int rc;
    connect_prepare(SOCK(fd), ai->ai_addr);
    SHIBA_BLOCKING(rc = connect(SOCK(fd), ai->ai_addr, (int)ai->ai_addrlen));
    if (rc == 0) {
      freeaddrinfo(list);
      return fd;
    }
    err = fail();
    closesocket(SOCK(fd));
  }
  freeaddrinfo(list);
  return err;
}

int shiba_rt_net_addr(int fd, int peer, uint8_t *family, uint8_t *ip, uint16_t *port) {
  struct sockaddr_storage ss;
  int len = sizeof ss;
  int rc = peer ? getpeername(SOCK(fd), (struct sockaddr *)&ss, &len)
                : getsockname(SOCK(fd), (struct sockaddr *)&ss, &len);
  if (rc != 0) {
    return fail();
  }
  return store((struct sockaddr *)&ss, family, ip, port);
}

intptr_t shiba_rt_net_recv(int fd, uint8_t *buf, size_t len) { return receive(fd, buf, len, 0); }

intptr_t shiba_rt_net_send(int fd, const uint8_t *buf, size_t len) {
  int n;
  SHIBA_BLOCKING(n = send(SOCK(fd), (const char *)buf, clamp_len(len), 0));
  return n == SOCKET_ERROR ? send_fail(WSAGetLastError()) : n;
}

// `shutdown(s, mode)`: 0, or the Winsock error. A clone made before its connect
// finished still believes it is not connected; SO_UPDATE_CONNECT_CONTEXT brings
// it up to date (and fails while the connect is going).
static int shut(SOCKET s, int mode) {
  if (shutdown(s, mode) == 0) {
    return 0;
  }
  int error = WSAGetLastError();
  if (error == WSAENOTCONN && setsockopt(s, SOL_SOCKET, SO_UPDATE_CONNECT_CONTEXT, NULL, 0) == 0) {
    return shutdown(s, mode) == 0 ? 0 : WSAGetLastError();
  }
  return error;
}

// `shutdown(Read)` does not wake a `recv` that is already waiting (Winsock has
// no way to cancel reads alone; `docs/windows.md`), `shutdown(Both)` does.
int shiba_rt_net_shutdown(int fd, int how) {
  SOCKET s = SOCK(fd);
  int mode = how == 0 ? SD_RECEIVE : how == 1 ? SD_SEND : SD_BOTH;
  int error = shut(s, mode);
  // Bound, but still not connected: a connect in progress, which this aborts.
  struct sockaddr_storage local;
  if (error == WSAENOTCONN && how != 0 && local_of(s, &local) == 0 &&
      ((struct sockaddr_in *)&local)->sin_port != 0) {
    mark_aborted(&local);
    // It may have connected meanwhile, with `connect_finish` past its look at
    // the marks: then the shutdown works now, and the mark must not stay.
    error = shut(s, mode);
    if (error != 0) {
      return 0;
    }
    aborted(s);
  }
  if (error != 0) {
    return -wsa_errno(error);
  }
  // Winsock leaves a `recv` that is already waiting asleep (a later one fails
  // at once), so cancel what waits on the socket every clone shares. That ends
  // a waiting send too, which `send_fail` reports as the closed connection it is.
  if (how == 2) {
    CancelIoEx((HANDLE)s, NULL);
  }
  return 0;
}

static void poller_close(int id);

void shiba_rt_net_close(int fd) {
  if ((fd & 3) == 1) {
    poller_close(fd);
    return;
  }
  closesocket(SOCK(fd));
}

int shiba_rt_net_set_timeout(int fd, int which, uint64_t secs, uint32_t nanos) {
  uint64_t ms = secs > 4000000ull ? 4000000000ull : secs * 1000 + nanos / 1000000;
  if (ms == 0 && nanos != 0) {
    ms = 1;
  }
  DWORD value = (DWORD)ms;
  int opt = which == 0 ? SO_RCVTIMEO : SO_SNDTIMEO;
  return setsockopt(SOCK(fd), SOL_SOCKET, opt, (const char *)&value, sizeof value) != 0 ? fail()
                                                                                       : 0;
}

int shiba_rt_net_set_nonblocking(int fd, int on) { return set_blocking(SOCK(fd), !on); }

// ---- UDP --------------------------------------------------------------------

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
    if (bind(SOCK(fd), ai->ai_addr, (int)ai->ai_addrlen) == 0) {
      // A datagram to a closed port must not fail the next receive with
      // WSAECONNRESET (Unix never reports it; Rust turns it off too).
      BOOL off = FALSE;
      DWORD ignored = 0;
      WSAIoctl(SOCK(fd), SIO_UDP_CONNRESET, &off, sizeof off, NULL, 0, &ignored, NULL, NULL);
      freeaddrinfo(list);
      return fd;
    }
    err = fail();
    closesocket(SOCK(fd));
  }
  freeaddrinfo(list);
  return err;
}

int shiba_rt_udp_connect(int fd, uint8_t family, const uint8_t *ip, uint16_t port) {
  struct sockaddr_storage ss;
  int slen = load(&ss, family, ip, port);
  return connect(SOCK(fd), (struct sockaddr *)&ss, slen) != 0 ? fail() : 0;
}

intptr_t shiba_rt_udp_send_to(int fd, const uint8_t *buf, size_t len, uint8_t family,
                              const uint8_t *ip, uint16_t port) {
  struct sockaddr_storage ss;
  int slen = load(&ss, family, ip, port);
  int n;
  SHIBA_BLOCKING(n = sendto(SOCK(fd), (const char *)buf, clamp_len(len), 0,
                            (struct sockaddr *)&ss, slen));
  return n == SOCKET_ERROR ? io_fail() : n;
}

intptr_t shiba_rt_udp_send_to_str(int fd, const uint8_t *buf, size_t len, const char *addr,
                                  size_t addr_len) {
  struct sockaddr_storage local;
  int llen = sizeof local;
  if (getsockname(SOCK(fd), (struct sockaddr *)&local, &llen) != 0) {
    return fail();
  }
  struct addrinfo *list;
  int err = resolve(addr, addr_len, SOCK_DGRAM, 0, local.ss_family, &list);
  if (err < 0) {
    return err;
  }
  int n;
  SHIBA_BLOCKING(n = sendto(SOCK(fd), (const char *)buf, clamp_len(len), 0, list->ai_addr,
                            (int)list->ai_addrlen));
  intptr_t result = n == SOCKET_ERROR ? io_fail() : n;
  freeaddrinfo(list);
  return result;
}

intptr_t shiba_rt_udp_recv_from(int fd, uint8_t *buf, size_t len, uint8_t *family, uint8_t *ip,
                                uint16_t *port) {
  struct sockaddr_storage from;
  int flen = sizeof from;
  int n;
  SHIBA_BLOCKING(n = recvfrom(SOCK(fd), (char *)buf, clamp_len(len), 0, (struct sockaddr *)&from,
                              &flen));
  if (n == SOCKET_ERROR) {
    // A datagram larger than `buf` is cut, as on Unix, not an error.
    if (WSAGetLastError() != WSAEMSGSIZE) {
      return io_fail();
    }
    n = clamp_len(len);
  }
  int err = store((struct sockaddr *)&from, family, ip, port);
  return err < 0 ? err : n;
}

// ---- files over sockets -----------------------------------------------------

// Bytes read from the file per send. TransmitFile is not used: client
// editions of Windows serve two of them at a time and queue the rest.
#define SEND_FILE_CHUNK (256 * 1024)

int64_t shiba_rt_net_send_file(int sock, int file, int64_t offset, uint64_t len) {
  char *buffer = malloc(SEND_FILE_CHUNK);
  if (buffer == NULL) {
    return -ENOMEM;
  }
  SOCKET s = SOCK(sock);
  uint64_t sent = 0;
  int64_t code = 0;
  while (sent < len) {
    uint64_t left = len - sent;
    intptr_t got = pread(file, buffer, left > SEND_FILE_CHUNK ? SEND_FILE_CHUNK : (size_t)left,
                         (long long)(offset + (int64_t)sent));
    if (got < 0) {
      code = -errno;
      break;
    }
    if (got == 0) {
      break;
    }
    intptr_t put = 0;
    while (put < got) {
      int n;
      SHIBA_BLOCKING(n = send(s, buffer + put, (int)(got - put), 0));
      if (n != SOCKET_ERROR) {
        put += n;
        continue;
      }
      int error = WSAGetLastError();
      if (error == WSAEWOULDBLOCK) {
        // Non-blocking: wait until it can be written, as ../net.c does.
        int ready = wait_socket(s, 1, -1);
        if (ready >= 0) {
          continue;
        }
        code = ready;
      } else {
        // A blocking socket's send timeout is EAGAIN, as on Unix.
        code = send_fail(error);
      }
      break;
    }
    if (code != 0) {
      // What went out before the failure counts, as a short sendfile does.
      sent += (uint64_t)put;
      break;
    }
    sent += (uint64_t)got;
  }
  free(buffer);
  return code != 0 && sent == 0 ? code : (int64_t)sent;
}

// The `std::net::Server` worker this thread is, for `std::net::detach`.
static __thread void *net_worker = NULL;

void *shiba_rt_net_worker(void) { return net_worker; }

void shiba_rt_net_set_worker(void *worker) { net_worker = worker; }

// ---- the poller: AFD poll requests on a completion port ----------------------

#define AFD_POLL_RECEIVE 0x0001
#define AFD_POLL_RECEIVE_EXPEDITED 0x0002
#define AFD_POLL_SEND 0x0004
#define AFD_POLL_DISCONNECT 0x0008
#define AFD_POLL_ABORT 0x0010
#define AFD_POLL_LOCAL_CLOSE 0x0020
#define AFD_POLL_ACCEPT 0x0080
#define AFD_POLL_CONNECT_FAIL 0x0100

#define IOCTL_AFD_POLL 0x00012024

#ifndef STATUS_SUCCESS
#define STATUS_SUCCESS ((NTSTATUS)0x00000000L)
#endif
#ifndef STATUS_CANCELLED
#define STATUS_CANCELLED ((NTSTATUS)0xC0000120L)
#endif
#ifndef STATUS_PENDING
#define STATUS_PENDING ((NTSTATUS)0x00000103L)
#endif

typedef struct {
  HANDLE handle;
  ULONG events;
  NTSTATUS status;
} afd_handle_info;

typedef struct {
  LARGE_INTEGER timeout;
  ULONG count;
  ULONG exclusive;
  afd_handle_info handles[1];
} afd_poll_info;

NTSYSAPI NTSTATUS NTAPI NtCancelIoFileEx(HANDLE file, PIO_STATUS_BLOCK request,
                                         PIO_STATUS_BLOCK status);

// One watched socket. While a request is in flight (`pending`), the kernel
// owns `iosb` and `info`: the entry is freed only after its completion.
typedef struct entry {
  SOCKET sock;
  SOCKET base;
  uint64_t token;
  int interest; // bits 1 read, 2 write, 4 once
  int armed;    // 0 after a one-shot event, until `modify`
  int pending;  // a request is in flight
  ULONG asked;  // the AFD events it asks for
  int removed;  // `remove`d (or the poller closed) while pending: free on completion
  int stale;    // what is in flight no longer matches: submit again on completion
  // In the poller's `due` list: submit at the start of the next wait.
  struct entry *due_prev, *due_next;
  int due;
  IO_STATUS_BLOCK iosb;
  afd_poll_info info;
} entry;

typedef struct poller {
  HANDLE port;
  HANDLE afd;
  SRWLOCK lock;
  // Open addressing on the socket value; `TOMB` marks a removed slot.
  entry **slots;
  size_t cap;
  size_t used; // live entries and tombstones
  size_t live;
  LONG in_flight; // requests not yet completed, for closing
  // Entries that reported an event and are level-triggered: their next
  // request goes in when a wait starts, after the program has acted on the
  // event (accepted, read), so it reports what is ready then (wepoll's way).
  entry *due;
} poller;

#define TOMB ((entry *)1)

static SRWLOCK pollers_lock = SRWLOCK_INIT;
static poller **pollers;
static int pollers_cap;

static poller *poller_get(int id) {
  if ((id & 3) != 1) {
    return NULL;
  }
  int index = id >> 2;
  AcquireSRWLockShared(&pollers_lock);
  poller *p = index < pollers_cap ? pollers[index] : NULL;
  ReleaseSRWLockShared(&pollers_lock);
  return p;
}

static size_t slot_of(SOCKET sock, size_t cap) {
  uint64_t h = (uint64_t)sock * 0x9E3779B97F4A7C15ull;
  return (size_t)(h >> 32) & (cap - 1);
}

static entry *table_find(poller *p, SOCKET sock) {
  if (p->cap == 0) {
    return NULL;
  }
  for (size_t i = slot_of(sock, p->cap);; i = (i + 1) & (p->cap - 1)) {
    entry *e = p->slots[i];
    if (e == NULL) {
      return NULL;
    }
    if (e != TOMB && e->sock == sock) {
      return e;
    }
  }
}

static int table_grow(poller *p) {
  size_t cap = p->cap == 0 ? 64 : p->live * 4 < p->cap ? p->cap : p->cap * 2;
  entry **slots = calloc(cap, sizeof *slots);
  if (slots == NULL) {
    return -ENOMEM;
  }
  for (size_t i = 0; i < p->cap; i++) {
    entry *e = p->slots[i];
    if (e != NULL && e != TOMB) {
      size_t j = slot_of(e->sock, cap);
      while (slots[j] != NULL) {
        j = (j + 1) & (cap - 1);
      }
      slots[j] = e;
    }
  }
  free(p->slots);
  p->slots = slots;
  p->cap = cap;
  p->used = p->live;
  return 0;
}

static int table_insert(poller *p, entry *e) {
  if ((p->used + 1) * 2 > p->cap) {
    int err = table_grow(p);
    if (err < 0) {
      return err;
    }
  }
  size_t i = slot_of(e->sock, p->cap);
  while (p->slots[i] != NULL && p->slots[i] != TOMB) {
    i = (i + 1) & (p->cap - 1);
  }
  if (p->slots[i] == NULL) {
    p->used++;
  }
  p->slots[i] = e;
  p->live++;
  return 0;
}

static void table_remove(poller *p, entry *e) {
  for (size_t i = slot_of(e->sock, p->cap);; i = (i + 1) & (p->cap - 1)) {
    if (p->slots[i] == e) {
      p->slots[i] = TOMB;
      p->live--;
      return;
    }
    if (p->slots[i] == NULL) {
      return;
    }
  }
}

// The AFD events `interest` asks for. Errors and hang-ups come with either
// direction, as epoll reports them.
static ULONG afd_events(int interest) {
  ULONG events = AFD_POLL_ABORT | AFD_POLL_CONNECT_FAIL | AFD_POLL_LOCAL_CLOSE;
  if (interest & 1) {
    events |= AFD_POLL_RECEIVE | AFD_POLL_RECEIVE_EXPEDITED | AFD_POLL_ACCEPT |
              AFD_POLL_DISCONNECT;
  }
  if (interest & 2) {
    events |= AFD_POLL_SEND;
  }
  return events;
}

static int wants(const entry *e) { return e->armed && (e->interest & 3) != 0; }

static void due_add(poller *p, entry *e) {
  if (e->due) {
    return;
  }
  e->due = 1;
  e->due_prev = NULL;
  e->due_next = p->due;
  if (p->due != NULL) {
    p->due->due_prev = e;
  }
  p->due = e;
}

static void due_drop(poller *p, entry *e) {
  if (!e->due) {
    return;
  }
  e->due = 0;
  if (e->due_prev != NULL) {
    e->due_prev->due_next = e->due_next;
  } else {
    p->due = e->due_next;
  }
  if (e->due_next != NULL) {
    e->due_next->due_prev = e->due_prev;
  }
  e->due_prev = e->due_next = NULL;
}

// Put the request `e` should have in flight, under the poller's lock.
static int submit(poller *p, entry *e) {
  due_drop(p, e);
  if (e->pending) {
    if (!wants(e) || e->asked != afd_events(e->interest)) {
      // Cancelled requests complete too; `stale` submits the new one then.
      e->stale = 1;
      NtCancelIoFileEx(p->afd, &e->iosb, &(IO_STATUS_BLOCK){0});
    }
    return 0;
  }
  if (!wants(e)) {
    return 0;
  }
  e->asked = afd_events(e->interest);
  e->info.timeout.QuadPart = INT64_MAX;
  e->info.count = 1;
  e->info.exclusive = FALSE;
  e->info.handles[0].handle = (HANDLE)e->base;
  e->info.handles[0].events = e->asked;
  e->info.handles[0].status = 0;
  e->iosb.Status = STATUS_PENDING;
  NTSTATUS status = NtDeviceIoControlFile(p->afd, NULL, NULL, e, &e->iosb, IOCTL_AFD_POLL,
                                          &e->info, sizeof e->info, &e->info, sizeof e->info);
  if (status != STATUS_SUCCESS && status != STATUS_PENDING) {
    return -wsa_errno((int)RtlNtStatusToDosError(status));
  }
  e->pending = 1;
  e->stale = 0;
  InterlockedIncrement(&p->in_flight);
  return 0;
}

static SOCKET base_socket(SOCKET sock) {
  SOCKET base = INVALID_SOCKET;
  DWORD bytes = 0;
  if (WSAIoctl(sock, SIO_BASE_HANDLE, NULL, 0, &base, sizeof base, &bytes, NULL, NULL) == 0 &&
      base != INVALID_SOCKET) {
    return base;
  }
  // A layered provider that hides the base socket still answers this one.
  if (WSAIoctl(sock, SIO_BSP_HANDLE_POLL, NULL, 0, &base, sizeof base, &bytes, NULL, NULL) == 0 &&
      base != INVALID_SOCKET) {
    return base;
  }
  return sock;
}

static HANDLE open_afd(void) {
  static const WCHAR name[] = L"\\Device\\Afd\\Shiba";
  UNICODE_STRING path = {sizeof name - sizeof name[0], sizeof name, (PWSTR)name};
  OBJECT_ATTRIBUTES attributes;
  InitializeObjectAttributes(&attributes, &path, 0, NULL, NULL);
  HANDLE afd = INVALID_HANDLE_VALUE;
  IO_STATUS_BLOCK iosb;
  NTSTATUS status = NtCreateFile(&afd, SYNCHRONIZE, &attributes, &iosb, NULL, 0,
                                 FILE_SHARE_READ | FILE_SHARE_WRITE, FILE_OPEN, 0, NULL, 0);
  if (status != STATUS_SUCCESS) {
    SetLastError(RtlNtStatusToDosError(status));
    return INVALID_HANDLE_VALUE;
  }
  return afd;
}

int shiba_rt_poll_new(void) {
  wsa();
  poller *p = calloc(1, sizeof *p);
  if (p == NULL) {
    return -ENOMEM;
  }
  InitializeSRWLock(&p->lock);
  p->port = CreateIoCompletionPort(INVALID_HANDLE_VALUE, NULL, 0, 0);
  p->afd = p->port == NULL ? INVALID_HANDLE_VALUE : open_afd();
  if (p->afd == INVALID_HANDLE_VALUE ||
      CreateIoCompletionPort(p->afd, p->port, 0, 0) == NULL ||
      !SetFileCompletionNotificationModes(p->afd, FILE_SKIP_SET_EVENT_ON_HANDLE)) {
    int err = -wsa_errno((int)GetLastError());
    if (p->afd != INVALID_HANDLE_VALUE) {
      CloseHandle(p->afd);
    }
    if (p->port != NULL) {
      CloseHandle(p->port);
    }
    free(p);
    return err == -EIO ? -ENOSYS : err;
  }
  AcquireSRWLockExclusive(&pollers_lock);
  int index = 0;
  while (index < pollers_cap && pollers[index] != NULL) {
    index++;
  }
  if (index == pollers_cap) {
    int cap = pollers_cap == 0 ? 8 : pollers_cap * 2;
    poller **grown = realloc(pollers, (size_t)cap * sizeof *grown);
    if (grown == NULL) {
      ReleaseSRWLockExclusive(&pollers_lock);
      CloseHandle(p->afd);
      CloseHandle(p->port);
      free(p);
      return -ENOMEM;
    }
    memset(grown + pollers_cap, 0, (size_t)(cap - pollers_cap) * sizeof *grown);
    pollers = grown;
    pollers_cap = cap;
  }
  pollers[index] = p;
  ReleaseSRWLockExclusive(&pollers_lock);
  return (index << 2) | 1;
}

int shiba_rt_poll_ctl(int id, int fd, int op, int interest, uint64_t token) {
  poller *p = poller_get(id);
  if (p == NULL) {
    return -EBADF;
  }
  SOCKET sock = SOCK(fd);
  int err = 0;
  AcquireSRWLockExclusive(&p->lock);
  entry *e = table_find(p, sock);
  if (op == 2) {
    if (e != NULL) {
      table_remove(p, e);
      due_drop(p, e);
      if (e->pending) {
        e->removed = 1;
        NtCancelIoFileEx(p->afd, &e->iosb, &(IO_STATUS_BLOCK){0});
      } else {
        free(e);
      }
    }
    ReleaseSRWLockExclusive(&p->lock);
    return 0;
  }
  if (e == NULL) {
    if (op == 1) {
      ReleaseSRWLockExclusive(&p->lock);
      return -ENOENT;
    }
    e = calloc(1, sizeof *e);
    if (e == NULL) {
      ReleaseSRWLockExclusive(&p->lock);
      return -ENOMEM;
    }
    e->sock = sock;
    e->base = base_socket(sock);
    err = table_insert(p, e);
    if (err < 0) {
      free(e);
      ReleaseSRWLockExclusive(&p->lock);
      return err;
    }
  } else if (op == 0) {
    // epoll forgets a closed socket; here its entry stays until a socket
    // with the same value is added again, which takes the entry over.
    e->base = base_socket(sock);
    if (e->pending) {
      e->stale = 1;
      NtCancelIoFileEx(p->afd, &e->iosb, &(IO_STATUS_BLOCK){0});
    }
  }
  e->token = token;
  e->interest = interest;
  e->armed = 1;
  err = submit(p, e);
  ReleaseSRWLockExclusive(&p->lock);
  return err;
}

// What one completed request says, as the flags of `shiba_rt_poll_wait`;
// 0 for nothing to report. Under the poller's lock.
static int completed(poller *p, entry *e) {
  e->pending = 0;
  InterlockedDecrement(&p->in_flight);
  if (e->removed) {
    free(e);
    return 0;
  }
  if (e->stale) {
    e->stale = 0;
    submit(p, e);
    return 0;
  }
  int flags = 0;
  NTSTATUS status = e->iosb.Status;
  if (status == STATUS_CANCELLED) {
    flags = 0;
  } else if (status < 0) {
    flags = 8;
  } else if (e->info.count >= 1) {
    ULONG got = e->info.handles[0].events;
    if (got & AFD_POLL_LOCAL_CLOSE) {
      // Closed without `remove`: forget it, as epoll does.
      table_remove(p, e);
      free(e);
      return 0;
    }
    if (got & (AFD_POLL_RECEIVE | AFD_POLL_RECEIVE_EXPEDITED | AFD_POLL_ACCEPT |
               AFD_POLL_DISCONNECT | AFD_POLL_ABORT)) {
      flags |= 1;
    }
    if (got & (AFD_POLL_SEND | AFD_POLL_CONNECT_FAIL)) {
      flags |= 2;
    }
    if (got & (AFD_POLL_DISCONNECT | AFD_POLL_ABORT)) {
      flags |= 4;
    }
    if (got & (AFD_POLL_ABORT | AFD_POLL_CONNECT_FAIL)) {
      flags |= 8;
    }
    // Only the directions asked for, plus hang-ups and errors.
    if (!(e->interest & 1)) {
      flags &= ~1;
    }
    if (!(e->interest & 2)) {
      flags &= ~2;
    }
  }
  if (flags != 0 && (e->interest & 4)) {
    e->armed = 0;
  }
  if (flags != 0 && wants(e)) {
    due_add(p, e);
  } else {
    submit(p, e);
  }
  return flags;
}

#define POLL_BATCH 256

int shiba_rt_poll_wait(int id, uint64_t *tokens, uint8_t *flags, int capacity, int timeout_ms) {
  poller *p = poller_get(id);
  if (p == NULL) {
    return -EBADF;
  }
  if (capacity > POLL_BATCH) {
    capacity = POLL_BATCH;
  }
  if (capacity <= 0) {
    return 0;
  }
  ULONGLONG deadline = timeout_ms < 0 ? 0 : GetTickCount64() + (ULONGLONG)timeout_ms;
  OVERLAPPED_ENTRY entries[POLL_BATCH];
  for (;;) {
    DWORD wait = INFINITE;
    if (timeout_ms >= 0) {
      ULONGLONG now = GetTickCount64();
      wait = now >= deadline ? 0 : (DWORD)(deadline - now);
    }
    if (p->due != NULL) {
      AcquireSRWLockExclusive(&p->lock);
      while (p->due != NULL) {
        submit(p, p->due);
      }
      ReleaseSRWLockExclusive(&p->lock);
    }
    ULONG got = 0;
    BOOL ok;
    SHIBA_BLOCKING(ok = GetQueuedCompletionStatusEx(p->port, entries, (ULONG)capacity, &got, wait,
                                                    FALSE));
    if (!ok) {
      DWORD error = GetLastError();
      if (error == WAIT_TIMEOUT) {
        return 0;
      }
      return -wsa_errno((int)error);
    }
    int n = 0;
    AcquireSRWLockExclusive(&p->lock);
    for (ULONG i = 0; i < got; i++) {
      entry *e = (entry *)entries[i].lpOverlapped;
      if (e == NULL) {
        continue;
      }
      uint64_t token = e->token;
      int bits = completed(p, e);
      if (bits != 0) {
        tokens[n] = token;
        flags[n] = (uint8_t)bits;
        n++;
      }
    }
    ReleaseSRWLockExclusive(&p->lock);
    if (n > 0) {
      return n;
    }
    // Nothing to report, as for a removed socket: what is ready may be behind it. Past the
    // deadline the next turn only takes what is there.
  }
}

static void poller_close(int id) {
  poller *p = poller_get(id);
  if (p == NULL) {
    return;
  }
  AcquireSRWLockExclusive(&pollers_lock);
  pollers[id >> 2] = NULL;
  ReleaseSRWLockExclusive(&pollers_lock);
  AcquireSRWLockExclusive(&p->lock);
  for (size_t i = 0; i < p->cap; i++) {
    entry *e = p->slots[i];
    if (e == NULL || e == TOMB) {
      continue;
    }
    if (e->pending) {
      e->removed = 1;
      NtCancelIoFileEx(p->afd, &e->iosb, &(IO_STATUS_BLOCK){0});
    } else {
      free(e);
    }
  }
  free(p->slots);
  p->slots = NULL;
  p->cap = 0;
  // The kernel writes each cancelled request's status block as it completes:
  // wait for every one before the memory goes.
  OVERLAPPED_ENTRY entries[64];
  int rounds = 0;
  while (p->in_flight > 0 && rounds++ < 100) {
    ULONG got = 0;
    if (!GetQueuedCompletionStatusEx(p->port, entries, 64, &got, 100, FALSE)) {
      continue;
    }
    for (ULONG i = 0; i < got; i++) {
      entry *e = (entry *)entries[i].lpOverlapped;
      if (e != NULL) {
        InterlockedDecrement(&p->in_flight);
        free(e);
      }
    }
  }
  ReleaseSRWLockExclusive(&p->lock);
  CloseHandle(p->afd);
  CloseHandle(p->port);
  free(p);
}

// ---- the waker: a connected loopback TCP pair ----------------------------------

int shiba_rt_poll_pipe(int *fds) {
  int listener = open_socket(AF_INET, SOCK_STREAM);
  if (listener < 0) {
    return listener;
  }
  struct sockaddr_in addr;
  memset(&addr, 0, sizeof addr);
  addr.sin_family = AF_INET;
  addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  int len = sizeof addr;
  int err = 0;
  int writer = -1;
  int reader = -1;
  if (bind(SOCK(listener), (struct sockaddr *)&addr, sizeof addr) != 0 ||
      listen(SOCK(listener), 1) != 0 ||
      getsockname(SOCK(listener), (struct sockaddr *)&addr, &len) != 0) {
    err = fail();
  }
  if (err == 0) {
    writer = open_socket(AF_INET, SOCK_STREAM);
    err = writer < 0 ? writer : 0;
  }
  if (err == 0 && connect(SOCK(writer), (struct sockaddr *)&addr, sizeof addr) != 0) {
    err = fail();
  }
  // Only our own writer may be the peer; drop any other local connector.
  for (int tries = 0; err == 0 && reader < 0; tries++) {
    SOCKET got = accept(SOCK(listener), NULL, NULL);
    if (got == INVALID_SOCKET) {
      err = fail();
      break;
    }
    struct sockaddr_in peer, self;
    int plen = sizeof peer, slen = sizeof self;
    if (getpeername(got, (struct sockaddr *)&peer, &plen) == 0 &&
        getsockname(SOCK(writer), (struct sockaddr *)&self, &slen) == 0 &&
        peer.sin_family == AF_INET && peer.sin_addr.s_addr == self.sin_addr.s_addr &&
        peer.sin_port == self.sin_port) {
      reader = (int)got;
    } else {
      closesocket(got);
      if (tries >= 16) {
        err = -EACCES;
      }
    }
  }
  closesocket(SOCK(listener));
  if (err == 0) {
    // Closed with a reset: each thread that waits has a pair, and Windows keeps the port of one
    // closed in order for minutes, until none is left. Only the writer, which closes last: a
    // reset of the reader would be an event of the poller.
    struct linger reset = {1, 0};
    setsockopt(SOCK(writer), SOL_SOCKET, SO_LINGER, (const char *)&reset, sizeof reset);
    SetHandleInformation((HANDLE)SOCK(reader), HANDLE_FLAG_INHERIT, 0);
    BOOL on = TRUE;
    setsockopt(SOCK(writer), IPPROTO_TCP, TCP_NODELAY, (const char *)&on, sizeof on);
    err = set_blocking(SOCK(reader), 0);
  }
  if (err == 0) {
    err = set_blocking(SOCK(writer), 0);
  }
  if (err != 0) {
    if (writer >= 0) {
      closesocket(SOCK(writer));
    }
    if (reader >= 0) {
      closesocket(SOCK(reader));
    }
    return err;
  }
  fds[0] = reader;
  fds[1] = writer;
  return 0;
}

int shiba_rt_poll_wake(int fd) {
  char byte = 1;
  if (send(SOCK(fd), &byte, 1, 0) == SOCKET_ERROR) {
    int error = WSAGetLastError();
    return error == WSAEWOULDBLOCK ? 0 : -wsa_errno(error);
  }
  return 0;
}

int shiba_rt_poll_drain(int fd) {
  char sink[64];
  for (;;) {
    int n = recv(SOCK(fd), sink, sizeof sink, 0);
    if (n > 0) {
      continue;
    }
    if (n == 0) {
      return 0;
    }
    int error = WSAGetLastError();
    return error == WSAEWOULDBLOCK ? 0 : -wsa_errno(error);
  }
}
