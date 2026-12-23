/*
 * repro.c - reproduce the Lattice Reveal "Detect USB" hang without the GUI.
 *
 * What cableservermain does when you click Detect:
 *   libsftcjtag.so is already loaded (it embeds an old libusb-1.0 and EXPORTS
 *   its libusb_* symbols), then libusbdriver.so calls usb_init() from
 *   libusb-0.1.so.4.  On Fedora that is libusb-compat, which calls the system
 *   libusb-1.0 -> libusb_ref_device resolves to the embedded old copy -> deadlock.
 *
 * This program mirrors that load order:
 *   1. dlopen(libsftcjtag.so.1, RTLD_GLOBAL)   (skip with --no-sftcjtag)
 *   2. dlopen(libusb-0.1.so.4,  RTLD_GLOBAL)
 *   3. usb_init(); usb_find_busses(); usb_find_devices(); list devices
 * A watchdog reports a HANG if any step takes longer than the timeout.
 *
 * Exit codes: 0 = OK, 1 = setup error, 2 = HANG.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <link.h>
#include <limits.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* Minimal libusb-0.1 ABI (identical in legacy 0.1.12 and libusb-compat). */
struct usb_device_descriptor {
    uint8_t  bLength, bDescriptorType;
    uint16_t bcdUSB;
    uint8_t  bDeviceClass, bDeviceSubClass, bDeviceProtocol, bMaxPacketSize0;
    uint16_t idVendor, idProduct, bcdDevice;
    uint8_t  iManufacturer, iProduct, iSerialNumber, bNumConfigurations;
};
struct usb_bus;
struct usb_device {
    struct usb_device *next, *prev;
    char filename[PATH_MAX + 1];
    struct usb_bus *bus;
    struct usb_device_descriptor descriptor;
    /* rest unused */
};
struct usb_bus {
    struct usb_bus *next, *prev;
    char dirname[PATH_MAX + 1];
    struct usb_device *devices;
    /* rest unused */
};

static volatile const char *stage = "start";
static int timeout_s = 5;

static void *watchdog(void *arg)
{
    (void)arg;
    sleep(timeout_s);
    fprintf(stderr, "\nRESULT: HANG - stuck in '%s' for >%ds (pid %d)\n",
            stage, timeout_s, getpid());
    fflush(stderr);
    if (getenv("REPRO_HOLD")) {   /* keep process alive so run_test.sh can eu-stack it */
        sleep(30);
    }
    _exit(2);
}

static void *must_dlopen(const char *name)
{
    void *h = dlopen(name, RTLD_NOW | RTLD_GLOBAL);
    if (!h) {
        fprintf(stderr, "dlopen(%s) failed: %s\n", name, dlerror());
        exit(1);
    }
    struct link_map *lm = NULL;
    dlinfo(h, RTLD_DI_LINKMAP, &lm);
    printf("  loaded %-22s -> %s\n", name, lm ? lm->l_name : "?");
    return h;
}

static void show_symbol_owner(const char *sym)
{
    void *p = dlsym(RTLD_DEFAULT, sym);
    Dl_info di;
    if (p && dladdr(p, &di))
        printf("  global '%s' resolves to %s\n", sym, di.dli_fname);
    else
        printf("  global '%s' not found\n", sym);
}

int main(int argc, char **argv)
{
    int load_sftcjtag = 1;
    for (int i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "--no-sftcjtag")) load_sftcjtag = 0;
        else if (!strncmp(argv[i], "--timeout=", 10)) timeout_s = atoi(argv[i] + 10);
        else { fprintf(stderr, "usage: %s [--no-sftcjtag] [--timeout=N]\n", argv[0]); return 1; }
    }

    setvbuf(stdout, NULL, _IOLBF, 0);   /* keep output even if we hang/get killed */
    pthread_t wd;
    pthread_create(&wd, NULL, watchdog, NULL);

    printf("Loading libraries (same order as cableservermain):\n");
    if (load_sftcjtag)
        must_dlopen("libsftcjtag.so.1");
    void *u0 = must_dlopen("libusb-0.1.so.4");

    show_symbol_owner("libusb_ref_device");
    show_symbol_owner("usb_init");

    void (*usb_init)(void)          = (void (*)(void))dlsym(u0, "usb_init");
    int  (*usb_find_busses)(void)   = (int (*)(void))dlsym(u0, "usb_find_busses");
    int  (*usb_find_devices)(void)  = (int (*)(void))dlsym(u0, "usb_find_devices");
    struct usb_bus *(*usb_get_busses)(void) =
        (struct usb_bus *(*)(void))dlsym(u0, "usb_get_busses");
    if (!usb_init || !usb_find_busses || !usb_find_devices || !usb_get_busses) {
        fprintf(stderr, "missing libusb-0.1 symbols\n");
        return 1;
    }

    printf("Calling libusb-0.1 API:\n");
    stage = "usb_init";          usb_init();
    stage = "usb_find_busses";   int nb = usb_find_busses();
    stage = "usb_find_devices";  int nd = usb_find_devices();
    printf("  usb_find_busses=%d usb_find_devices=%d\n", nb, nd);

    stage = "enumerate";
    int ftdi = 0;
    for (struct usb_bus *b = usb_get_busses(); b; b = b->next)
        for (struct usb_device *d = b->devices; d; d = d->next) {
            int is_cable = d->descriptor.idVendor == 0x0403 || d->descriptor.idVendor == 0x1134;
            if (is_cable) ftdi++;
            printf("  %s/%s  %04x:%04x%s\n", b->dirname, d->filename,
                   d->descriptor.idVendor, d->descriptor.idProduct,
                   is_cable ? "   <-- Lattice/FTDI cable" : "");
        }

    printf("\nRESULT: OK - enumeration finished, %d cable(s) seen\n", ftdi);
    return 0;
}
