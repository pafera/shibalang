#include "shiba_directories.h"

#ifdef _WIN32

#define WIN32_LEAN_AND_MEAN
#include <windows.h>

// Loaded by name, so that nothing more has to be linked.
typedef HRESULT(WINAPI *known_folder_fn)(const GUID *, DWORD, HANDLE, PWSTR *);
typedef void(WINAPI *free_fn)(void *);

int32_t shiba_known_folder(uint32_t id1, uint32_t id2, uint32_t id3, uint32_t id4,
                           uint8_t *out, int32_t cap) {
    HMODULE shell = LoadLibraryExW(L"shell32.dll", NULL, LOAD_LIBRARY_SEARCH_SYSTEM32);
    HMODULE ole = LoadLibraryExW(L"ole32.dll", NULL, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!shell || !ole) return -1;
    known_folder_fn known = (known_folder_fn)(void *)GetProcAddress(shell, "SHGetKnownFolderPath");
    free_fn release = (free_fn)(void *)GetProcAddress(ole, "CoTaskMemFree");
    if (!known || !release) return -1;

    GUID id;
    id.Data1 = id1;
    id.Data2 = (WORD)(id2 >> 16);
    id.Data3 = (WORD)id2;
    for (int i = 0; i < 4; i++) {
        id.Data4[i] = (BYTE)(id3 >> (24 - 8 * i));
        id.Data4[i + 4] = (BYTE)(id4 >> (24 - 8 * i));
    }
    PWSTR path = NULL;
    int32_t length = -1;
    if (known(&id, 0, NULL, &path) == S_OK && path) {
        int wide = lstrlenW(path);
        int size = WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, path, wide, (char *)out, cap, NULL, NULL);
        if (size > 0) length = size;
    }
    release(path);
    return length;
}

int32_t shiba_account_home(uint8_t *out, int32_t cap) {
    (void)out, (void)cap;
    return -1;
}

#else

#ifdef __wasi__

int32_t shiba_account_home(uint8_t *out, int32_t cap) {
    (void)out, (void)cap;
    return -1;
}

#else

#include <pwd.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int32_t shiba_account_home(uint8_t *out, int32_t cap) {
    long size = sysconf(_SC_GETPW_R_SIZE_MAX);
    if (size < 512) size = 512;
    char *text = malloc((size_t)size);
    if (!text) return -1;
    struct passwd user, *found = NULL;
    int32_t length = -1;
    if (getpwuid_r(getuid(), &user, text, (size_t)size, &found) == 0 && found && user.pw_dir) {
        size_t bytes = strlen(user.pw_dir);
        if (bytes > 0 && bytes <= (size_t)cap) {
            memcpy(out, user.pw_dir, bytes);
            length = (int32_t)bytes;
        }
    }
    free(text);
    return length;
}

#endif

int32_t shiba_known_folder(uint32_t id1, uint32_t id2, uint32_t id3, uint32_t id4,
                           uint8_t *out, int32_t cap) {
    (void)id1, (void)id2, (void)id3, (void)id4, (void)out, (void)cap;
    return -1;
}

#endif
