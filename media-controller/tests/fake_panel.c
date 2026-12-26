// The TF790's devices, for running the real program on a PC. Preloaded into it by touchscreen.rs.
//
// /dev/fb0 and /dev/disp become files in $FAKE_PANEL, where the test finds the picture and a log of
// the brightness. The touchscreen and the power key are named pipes there, called touch and power;
// the test writes input events into them, and the questions evdev asks about them are answered here.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fb.h>
#include <linux/input.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define DISP_LCD_SET_BRIGHTNESS 0x102
#define DISP_LCD_GET_BRIGHTNESS 0x103

static int brightness = 128;

static const char *in_panel(const char *name, char *path, size_t size) {
    snprintf(path, size, "%s/%s", getenv("FAKE_PANEL"), name);
    return path;
}

static int open_device(const char *symbol, const char *path, int flags, mode_t mode) {
    char replacement[4096];
    if (!strcmp(path, "/dev/fb0")) path = in_panel("fb0", replacement, sizeof replacement);
    if (!strcmp(path, "/dev/disp")) path = in_panel("disp", replacement, sizeof replacement);
    int (*real)(const char *, int, ...) = (int (*)(const char *, int, ...))dlsym(RTLD_NEXT, symbol);
    return real(path, flags, mode);
}

int open(const char *path, int flags, ...) {
    va_list arguments;
    va_start(arguments, flags);
    mode_t mode = flags & (O_CREAT | O_TMPFILE) ? va_arg(arguments, mode_t) : 0;
    va_end(arguments);
    return open_device("open", path, flags, mode);
}

int open64(const char *path, int flags, ...) {
    va_list arguments;
    va_start(arguments, flags);
    mode_t mode = flags & (O_CREAT | O_TMPFILE) ? va_arg(arguments, mode_t) : 0;
    va_end(arguments);
    return open_device("open64", path, flags, mode);
}

// The vendor's display library is replaced by the two functions below.
void *dlopen(const char *path, int flags) {
    void *(*real)(const char *, int) = (void *(*)(const char *, int))dlsym(RTLD_NEXT, "dlopen");
    return real(path && strstr(path, "libhwdisplay.so") ? NULL : path, flags);
}
int layer_get_para(void *parameters) { (void)parameters; return 0; }
int layer_set_para(void *parameters) { (void)parameters; return 0; }

static void set_bit(void *bits, size_t size, int bit) {
    if ((size_t)bit / 8 < size) ((unsigned char *)bits)[bit / 8] |= 1 << bit % 8;
}

static int input_ioctl(int is_touch, unsigned long request, void *argument) {
    size_t size = _IOC_SIZE(request);
    unsigned number = _IOC_NR(request);
    if (_IOC_DIR(request) & _IOC_READ) memset(argument, 0, size);
    if (number == 0x20) {
        set_bit(argument, size, EV_SYN);
        set_bit(argument, size, EV_KEY);
        if (is_touch) set_bit(argument, size, EV_ABS);
    } else if (number == 0x20 + EV_KEY) {
        set_bit(argument, size, is_touch ? BTN_TOUCH : KEY_POWER);
    } else if (number == 0x20 + EV_ABS && is_touch) {
        set_bit(argument, size, ABS_X);
        set_bit(argument, size, ABS_Y);
    } else if (number == 0x40 + ABS_X) {
        ((struct input_absinfo *)argument)->maximum = 1599;
    } else if (number == 0x40 + ABS_Y) {
        ((struct input_absinfo *)argument)->maximum = 599;
    }
    return 0;
}

int ioctl(int device, unsigned long request, ...) {
    va_list arguments;
    va_start(arguments, request);
    void *argument = va_arg(arguments, void *);
    va_end(arguments);

    char link[64], path[4096] = "";
    snprintf(link, sizeof link, "/proc/self/fd/%d", device);
    ssize_t length = readlink(link, path, sizeof path - 1);
    const char *name = length > 0 ? strrchr(path, '/') : NULL;
    if (name && !strncmp(path, getenv("FAKE_PANEL"), strlen(getenv("FAKE_PANEL")))) {
        if (!strcmp(name, "/fb0") && request == FBIOGET_VSCREENINFO) {
            struct fb_var_screeninfo *screen = argument;
            memset(screen, 0, sizeof *screen);
            screen->xres = 1600;
            screen->yres = 600;
            screen->bits_per_pixel = 32;
            return 0;
        }
        if (!strcmp(name, "/disp") && request == DISP_LCD_GET_BRIGHTNESS) return brightness;
        if (!strcmp(name, "/disp") && request == DISP_LCD_SET_BRIGHTNESS) {
            brightness = (int)((unsigned long *)argument)[1];
            char line[16];
            int bytes = snprintf(line, sizeof line, "%d\n", brightness);
            return write(device, line, bytes) == bytes ? 0 : -1;
        }
        if (_IOC_TYPE(request) == 'E')
            return input_ioctl(!strcmp(name, "/touch"), request, argument);
    }
    int (*real)(int, unsigned long, ...) =
        (int (*)(int, unsigned long, ...))dlsym(RTLD_NEXT, "ioctl");
    return real(device, request, argument);
}
