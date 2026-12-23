#ifndef SHIBA_TLS_H
#define SHIBA_TLS_H

#include <stdint.h>

// Every handle is an int64_t so shiba never sees a pointer type: 0 is null.
// Strings are passed as pointer plus length, never as a NUL-terminated buffer,
// because a shiba `&str` is not guaranteed to be NUL-terminated.
//
// A function that can fail takes `err`/`err_cap`: on failure the buffer holds a
// NUL-terminated message, which the shiba layer copies out and turns into the
// error it returns.

/// Copies the OpenSSL version text into `out` (NUL-terminated, at most `cap`
/// bytes) and returns its length, or -1 when it does not fit.
int32_t shiba_tls_version(char *out, int32_t cap);

// --- server -------------------------------------------------------------

/// Builds a server context from a PEM certificate and its PEM private key.
/// Returns 0 and fills `err` when either does not parse or they do not match.
int64_t shiba_tls_context(const char *cert_pem, int32_t cert_len,
                        const char *key_pem, int32_t key_len,
                        char *err, int32_t err_cap);

/// Frees a context. Sessions made from it stay valid.
void shiba_tls_context_free(int64_t context);

/// Runs the server handshake over a connected socket. The fd stays owned by
/// the caller. Returns 0 on failure.
int64_t shiba_tls_accept(int64_t context, int32_t fd, char *err, int32_t err_cap);

/// A server session over a memory BIO pair instead of a socket: the caller
/// drives it with the `shiba_tls_mem_*` calls, as a client does.
int64_t shiba_tls_accept_mem(int64_t context, char *err, int32_t err_cap);

// --- client -------------------------------------------------------------

/// Builds the shared client contexts (trust-store load) ahead of the first
/// connect. 0 on success, -1 with `err` filled.
int32_t shiba_tls_warm(char *err, int32_t err_cap);

/// How many certificates the platform's store adds to an empty store
/// (macOS roots its trust settings admit for SSL, the first Linux bundle), -1
/// when none can be made.
int32_t shiba_tls_system_roots(void);

/// Whether macOS trust settings admit a root. `spec` is, per domain,
/// an entry count (-1: the cert has no settings there) then that many
/// (policy 0 none/1 SSL/2 other, result -1 absent or kSecTrustSettingsResult,
/// constrained 0/1: an application, policy string, key usage or allowed
/// error) triples. 1 admit, 0 skip, -1 malformed.
int32_t shiba_tls_trust_verdict(const int32_t *spec, int32_t len);

/// The index of the first newline-separated path that is a regular
/// file, or -1 (the Linux bundle probe's selection).
int32_t shiba_tls_first_file(const char *paths_nl, int32_t len);

/// Connects TLS over a connected socket, sending `host` as SNI. With
/// `verify_peer` the certificate chain is checked against the system's trust
/// store and the name is matched; without it nothing is verified and the
/// caller compares `fingerprint32` (SHA-256 of the leaf DER) with its pin.
/// A verified connect fails on an empty `host` or one containing NUL.
/// Returns 0 on failure.
int64_t shiba_tls_connect(int32_t fd, const char *host, int32_t host_len,
                        uint8_t *fingerprint32, int32_t verify_peer, char *err,
                        int32_t err_cap);

// --- a client session over a caller-driven transport --------------------

/// Starts a client session over a memory BIO pair instead of a socket: the
/// caller feeds it the bytes it received (`shiba_tls_mem_in`) and sends the
/// bytes it hands back (`shiba_tls_mem_out`). The checks are
/// `shiba_tls_connect`'s. Returns 0 on failure.
int64_t shiba_tls_client_mem(const char *host, int32_t host_len, int32_t verify_peer,
                             char *err, int32_t err_cap);
/// Advances the handshake: 0 done, -2 feed bytes, -3 send bytes, -1 failed.
int32_t shiba_tls_mem_handshake(int64_t session, char *err, int32_t err_cap);

/// SHA-256 of the peer's leaf into `out32` (32 bytes): 0, or -1.
int32_t shiba_tls_mem_fingerprint(int64_t session, uint8_t *out32, char *err,
                                  int32_t err_cap);

/// Bytes to send, into `buf`: their length, 0 when none are waiting.
int32_t shiba_tls_mem_out(int64_t session, uint8_t *buf, int32_t len);

/// Bytes received from the transport: how many were taken, or -1.
int32_t shiba_tls_mem_in(int64_t session, const uint8_t *buf, int32_t len);

/// Reads up to `len` bytes: >0 the count, 0 close_notify, -2 feed bytes,
/// -3 send bytes, -4 EOF without close_notify, -1 an error.
int32_t shiba_tls_mem_read(int64_t session, uint8_t *buf, int32_t len, char *err,
                           int32_t err_cap);

/// Writes up to `len` bytes: >0 the count, -2 feed bytes, -3 send bytes,
/// -1 an error.
int32_t shiba_tls_mem_write(int64_t session, const uint8_t *buf, int32_t len,
                            char *err, int32_t err_cap);

/// Queues the close_notify: 0 done, -2/-3 as above, -1 an error.
int32_t shiba_tls_mem_shutdown(int64_t session);

/// Frees a memory session. The transport stays open.
void shiba_tls_mem_close(int64_t session);

// --- a session, either side --------------------------------------------
/// Reads up to `len` bytes: >0 the count, 0 end of stream (close_notify), -2 a
/// socket timeout, -3 EOF without close_notify, -1 an error (`err` filled).
int32_t shiba_tls_read(int64_t session, uint8_t *buf, int32_t len, char *err,
                     int32_t err_cap);

/// Writes up to `len` bytes: >0 the count, -2 a socket timeout, -1 an error.
int32_t shiba_tls_write(int64_t session, const uint8_t *buf, int32_t len, char *err,
                      int32_t err_cap);

/// Sends the close_notify and frees the session. The fd stays open.
int32_t shiba_tls_close(int64_t session);

// --- certificate helpers ------------------------------------------------

/// SHA-256 of the first certificate in a PEM document, as 32 raw bytes.
/// 0 on success, -1 when the PEM holds no certificate.
int32_t shiba_tls_pem_fingerprint(const char *pem, int32_t pem_len, uint8_t *out32,
                                char *err, int32_t err_cap);

/// 0 when the key belongs to the certificate, -1 when it does not, -2 when
/// either cannot be parsed.
int32_t shiba_tls_pair_matches(const char *cert_pem, int32_t cert_len,
                             const char *key_pem, int32_t key_len, char *err,
                             int32_t err_cap);

/// Generates a self-signed ECDSA P-256 pair, its CN the first name, with the newline-separated `names`
/// as subjectAltNames (a name that parses as an address becomes an IP SAN, the
/// rest become DNS names). Writes `cert PEM`, a NUL byte, then `key PEM` into
/// `out` and returns that total length, or -1 when it does not fit `cap`.
int32_t shiba_tls_generate(const char *names_nl, int32_t names_len, uint8_t *out,
                         int32_t cap, char *err, int32_t err_cap);

#endif
