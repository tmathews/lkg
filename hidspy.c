/* LD_PRELOAD shim that logs every hidapi call Looking Glass Bridge makes,
 * so we can learn how it reads calibration off the panel over HID and
 * reimplement it natively (lkg-core M2). Wraps the bundled libhidapi's
 * open/read/write/get_feature entry points, dumping buffers as hex. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

static FILE *spylog(void) {
    static FILE *f = NULL;
    if (!f) {
        const char *p = getenv("HIDSPY_LOG");
        f = fopen(p ? p : "/tmp/hidspy.log", "a");
        if (!f) f = stderr;
        setvbuf(f, NULL, _IOLBF, 0);
    }
    return f;
}

static void dump(const char *tag, const void *buf, long n) {
    FILE *f = spylog();
    fprintf(f, "%s len=%ld", tag, n);
    if (n > 0 && buf) {
        fprintf(f, " [");
        const unsigned char *b = buf;
        long lim = n < 64 ? n : 64;
        for (long i = 0; i < lim; i++) fprintf(f, "%02x", b[i]);
        if (n > lim) fprintf(f, "...");
        fprintf(f, "]");
    }
    fprintf(f, "\n");
}

/* hidapi is opaque; we only pass the pointer through. */
typedef struct hid_device_ hid_device;

hid_device *hid_open(unsigned short vid, unsigned short pid, const wchar_t *serial) {
    static hid_device *(*real)(unsigned short, unsigned short, const wchar_t *);
    if (!real) real = dlsym(RTLD_NEXT, "hid_open");
    hid_device *d = real(vid, pid, serial);
    fprintf(spylog(), "hid_open(%04x:%04x) -> %p\n", vid, pid, (void *)d);
    return d;
}

hid_device *hid_open_path(const char *path) {
    static hid_device *(*real)(const char *);
    if (!real) real = dlsym(RTLD_NEXT, "hid_open_path");
    hid_device *d = real(path);
    fprintf(spylog(), "hid_open_path(%s) -> %p\n", path ? path : "(null)", (void *)d);
    return d;
}

int hid_get_feature_report(hid_device *d, unsigned char *data, size_t len) {
    static int (*real)(hid_device *, unsigned char *, size_t);
    if (!real) real = dlsym(RTLD_NEXT, "hid_get_feature_report");
    int n = real(d, data, len);
    fprintf(spylog(), "hid_get_feature_report(report_id=%02x request_len=%zu)", data ? data[0] : 0, len);
    dump(" ->", data, n);
    return n;
}

int hid_send_feature_report(hid_device *d, const unsigned char *data, size_t len) {
    static int (*real)(hid_device *, const unsigned char *, size_t);
    if (!real) real = dlsym(RTLD_NEXT, "hid_send_feature_report");
    dump("hid_send_feature_report", data, (long)len);
    return real(d, data, len);
}

int hid_write(hid_device *d, const unsigned char *data, size_t len) {
    static int (*real)(hid_device *, const unsigned char *, size_t);
    if (!real) real = dlsym(RTLD_NEXT, "hid_write");
    dump("hid_write", data, (long)len);
    return real(d, data, len);
}

int hid_read(hid_device *d, unsigned char *data, size_t len) {
    static int (*real)(hid_device *, unsigned char *, size_t);
    if (!real) real = dlsym(RTLD_NEXT, "hid_read");
    int n = real(d, data, len);
    dump("hid_read ->", data, n);
    return n;
}

int hid_read_timeout(hid_device *d, unsigned char *data, size_t len, int ms) {
    static int (*real)(hid_device *, unsigned char *, size_t, int);
    if (!real) real = dlsym(RTLD_NEXT, "hid_read_timeout");
    int n = real(d, data, len, ms);
    dump("hid_read_timeout ->", data, n);
    return n;
}
