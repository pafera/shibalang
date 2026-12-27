#include "shiba_wincred.h"

#ifdef _WIN32
#include <windows.h>
#include <wincred.h>
#pragma comment(lib, "advapi32.lib")

static void erase(CREDENTIALW *cred) {
    if (cred->CredentialBlob != NULL) {
        SecureZeroMemory(cred->CredentialBlob, cred->CredentialBlobSize);
    }
    CredFree(cred);
}

int32_t shiba_wincred_present(void) {
    return 1;
}

uint32_t shiba_wincred_read(const uint16_t *target, uint8_t *out, uint32_t cap, uint32_t *len) {
    CREDENTIALW *cred = NULL;
    if (!CredReadW((LPCWSTR)target, CRED_TYPE_GENERIC, 0, &cred)) {
        return GetLastError();
    }
    *len = cred->CredentialBlobSize;
    if (*len > 0 && *len <= cap) {
        memcpy(out, cred->CredentialBlob, *len);
    }
    erase(cred);
    return 0;
}

uint32_t shiba_wincred_write(const uint16_t *target, const uint16_t *user, uint32_t persist,
                             const uint8_t *secret, uint32_t len) {
    static WCHAR empty[1];
    CREDENTIALW *old = NULL;
    CREDENTIALW cred = {0};
    uint32_t code;
    cred.Type = CRED_TYPE_GENERIC;
    cred.TargetName = (LPWSTR)target;
    cred.UserName = (LPWSTR)user;
    cred.TargetAlias = empty;
    cred.Comment = empty;
    cred.Persist = persist;
    cred.CredentialBlob = (LPBYTE)secret;
    cred.CredentialBlobSize = len;
    if (CredReadW((LPCWSTR)target, CRED_TYPE_GENERIC, 0, &old)) {
        cred.UserName = old->UserName ? old->UserName : empty;
        cred.TargetAlias = old->TargetAlias ? old->TargetAlias : empty;
        cred.Comment = old->Comment ? old->Comment : empty;
    } else {
        old = NULL;
    }
    code = CredWriteW(&cred, 0) ? 0 : GetLastError();
    if (old != NULL) {
        erase(old);
    }
    return code;
}

uint32_t shiba_wincred_delete(const uint16_t *target) {
    return CredDeleteW((LPCWSTR)target, CRED_TYPE_GENERIC, 0) ? 0 : GetLastError();
}

#else

int32_t shiba_wincred_present(void) {
    return 0;
}

uint32_t shiba_wincred_read(const uint16_t *target, uint8_t *out, uint32_t cap, uint32_t *len) {
    (void)target, (void)out, (void)cap, (void)len;
    return 1;
}

uint32_t shiba_wincred_write(const uint16_t *target, const uint16_t *user, uint32_t persist,
                             const uint8_t *secret, uint32_t len) {
    (void)target, (void)user, (void)persist, (void)secret, (void)len;
    return 1;
}

uint32_t shiba_wincred_delete(const uint16_t *target) {
    (void)target;
    return 1;
}

#endif
