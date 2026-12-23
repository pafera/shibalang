#include "shiba_fonts.h"

#include <dlfcn.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { OK = 0, UNAVAILABLE = 3, OTHER = 4, INVALID = 5 };

static void set_err(char *err, int32_t cap, const char *format, ...) {
    va_list args;
    if (err == NULL || cap <= 0) return;
    va_start(args, format);
    vsnprintf(err, (size_t)cap, format, args);
    va_end(args);
}

// The system headers are not included, so this compiles on every host and the
// machinery simply is not there off macOS. Everything AppKit-side goes through
// the Objective-C runtime exactly as `packages/webview` does, with `objc_msgSend`
// and friends resolved by dlsym instead of linked.
typedef void *id;
typedef void *sel;

static void *msg_send;
static id (*get_class)(const char *);
static sel (*register_sel)(const char *);
static void *(*pool_push)(void);
static void (*pool_pop)(void *);
static int fonts_ok;
static pthread_once_t fonts_once = PTHREAD_ONCE_INIT;

#define FONTS_SYM(handle, field, name)                                                     \
    do {                                                                                   \
        *(void **)&field = dlsym(handle, name);                                            \
        if (field == NULL) return;                                                         \
    } while (0)

static void fonts_load(void) {
#ifdef __APPLE__
    void *appkit = dlopen("/System/Library/Frameworks/AppKit.framework/AppKit",
                          RTLD_LAZY | RTLD_GLOBAL);
    void *objc = dlopen("/usr/lib/libobjc.A.dylib", RTLD_LAZY | RTLD_LOCAL);
    if (appkit == NULL || objc == NULL) return;
    FONTS_SYM(objc, msg_send, "objc_msgSend");
    FONTS_SYM(objc, get_class, "objc_getClass");
    FONTS_SYM(objc, register_sel, "sel_registerName");
    FONTS_SYM(objc, pool_push, "objc_autoreleasePoolPush");
    FONTS_SYM(objc, pool_pop, "objc_autoreleasePoolPop");
    fonts_ok = 1;
#endif
}

static int fonts_ready(void) {
    pthread_once(&fonts_once, fonts_load);
    return fonts_ok;
}

static id msg0(id object, const char *name) {
    return ((id (*)(id, sel))msg_send)(object, register_sel(name));
}

static uint64_t msg_count(id object) {
    return ((uint64_t (*)(id, sel))msg_send)(object, register_sel("count"));
}

static uint64_t msg_len(id object) {
    return ((uint64_t (*)(id, sel))msg_send)(object, register_sel("length"));
}


static const char *msg_cstr(id object, const char *name) {
    return ((const char *(*)(id, sel))msg_send)(object, register_sel(name));
}

typedef struct {
    char *buf;
    size_t len;
    size_t cap;
} pack;

// Appends one NUL-terminated name; 0 on allocation failure.
static int pack_push(pack *p, const char *name) {
    size_t n = strlen(name) + 1;
    if (p->len + n > p->cap) {
        size_t cap = p->cap == 0 ? 4096 : p->cap;
        while (cap < p->len + n) cap *= 2;
        char *next = (char *)realloc(p->buf, cap);
        if (next == NULL) return 0;
        p->buf = next;
        p->cap = cap;
    }
    memcpy(p->buf + p->len, name, n);
    p->len += n;
    return 1;
}

// NSFixedPitchFontMask (1 << 10), the trait the caller's JXA used. Spelled as a
// literal for the same reason `packages/webview` spells its AppKit constants.
enum { FIXED_PITCH_MASK = 1 << 10 };

static int collect(int32_t monospace, pack *out_pack, char *err, int32_t err_cap) {
    id manager_class = get_class("NSFontManager");
    if (manager_class == NULL) {
        set_err(err, err_cap, "NSFontManager class not found");
        return UNAVAILABLE;
    }
    id manager = msg0(manager_class, "sharedFontManager");
    if (manager == NULL) {
        set_err(err, err_cap, "NSFontManager sharedFontManager is nil");
        return UNAVAILABLE;
    }
    id names;
    if (monospace != 0) {
        names = ((id (*)(id, sel, uint64_t))msg_send)(
            manager, register_sel("availableFontNamesWithTraits:"),
            (uint64_t)FIXED_PITCH_MASK);
    } else {
        names = msg0(manager, "availableFontFamilies");
    }
    if (names == NULL) {
        set_err(err, err_cap, "font enumeration returned nil");
        return OTHER;
    }
    id font_class = monospace != 0 ? get_class("NSFont") : NULL;
    uint64_t count = msg_count(names);
    int code = OK;
    for (uint64_t i = 0; i < count; i++) {
        id item = ((id (*)(id, sel, uint64_t))msg_send)(names,
                                                        register_sel("objectAtIndex:"), i);
        if (item == NULL) continue;
        if (monospace != 0) {
            // A fixed-pitch font name is not a family: resolve it and take the
            // family, as the caller's JXA did. A name with no font is skipped.
            id font = font_class == NULL
                          ? NULL
                          : ((id (*)(id, sel, id, double))msg_send)(
                                font_class, register_sel("fontWithName:size:"), item, 12.0);
            if (font == NULL) continue;
            item = msg0(font, "familyName");
            if (item == NULL) continue;
        }
        const char *utf8 = msg_cstr(item, "UTF8String");
        if (utf8 == NULL) continue;
        // UTF8String stops at the first NUL, so a name holding an embedded
        // U+0000 would silently truncate; its UTF-8 byte length is then
        // shorter than its UTF-16 length (`length`). Skip such names (font
        // names never contain U+0000 in practice); pack_push may then rely
        // on strlen.
        if (strlen(utf8) < msg_len(item)) continue;
        if (!pack_push(out_pack, utf8)) {
            set_err(err, err_cap, "out of memory collecting font names");
            code = OTHER;
            break;
        }
    }
    // Although availableFontFamilies is declared a copy property, NSFontManager
    // hands back its cached array autoreleased (one call raises the
    // retain count by one and the autorelease pool balances it; releasing it
    // here as well drains the manager's cache to zero and dangling-pointers
    // the next call). The caller's pool drains it, so nothing is owed.
    return code;
}

int32_t shiba_fonts_list(int32_t monospace, uint8_t *out, int32_t cap, int32_t *out_len,
                         char *err, int32_t err_cap) {
    if (out_len == NULL) {
        set_err(err, err_cap, "out_len must not be null");
        return INVALID;
    }
    *out_len = 0;
    if (cap < 0 || (out == NULL && cap > 0)) {
        set_err(err, err_cap, "cap must be >= 0, and out must not be null when cap > 0");
        return INVALID;
    }
    if (!fonts_ready()) {
        set_err(err, err_cap, "AppKit could not be loaded (fonts are macOS-only)");
        return UNAVAILABLE;
    }
    void *pool = pool_push();
    pack packed = {NULL, 0, 0};
    int code = collect(monospace, &packed, err, err_cap);
    pool_pop(pool);
    if (code == OK) {
        if (packed.len > INT32_MAX) {
            set_err(err, err_cap, "font list too large");
            code = OTHER;
        } else {
            *out_len = (int32_t)packed.len;
            if (packed.len <= (size_t)cap && packed.len > 0) {
                memcpy(out, packed.buf, packed.len);
            }
        }
    }
    free(packed.buf);
    return code;
}
