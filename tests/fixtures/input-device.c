// Virtual devices for the isolated libinput integration test.
// Closing its descriptor (including on SIGTERM) removes the virtual device.
#include <stdlib.h>
#include <fcntl.h>
#include <linux/uinput.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static void check(int result, const char *operation) {
    if (result < 0) {
        perror(operation);
        exit(EXIT_FAILURE);
    }
}

static void add_axis(int fd, unsigned code, int maximum, int resolution) {
    struct uinput_abs_setup axis = {
        .code = code,
        .absinfo = {.maximum = maximum, .resolution = resolution},
    };
    check(ioctl(fd, UI_SET_ABSBIT, code), "UI_SET_ABSBIT");
    check(ioctl(fd, UI_ABS_SETUP, &axis), "UI_ABS_SETUP");
}

static void configure_clickpad(int fd) {
    check(ioctl(fd, UI_SET_EVBIT, EV_ABS), "UI_SET_EVBIT");
    check(ioctl(fd, UI_SET_PROPBIT, INPUT_PROP_POINTER), "UI_SET_PROPBIT");
    check(ioctl(fd, UI_SET_PROPBIT, INPUT_PROP_BUTTONPAD), "UI_SET_PROPBIT");
    const unsigned keys[] = {BTN_LEFT, BTN_TOUCH, BTN_TOOL_FINGER,
                             BTN_TOOL_DOUBLETAP, BTN_TOOL_TRIPLETAP};
    for (unsigned i = 0; i < sizeof(keys) / sizeof(keys[0]); i++)
        check(ioctl(fd, UI_SET_KEYBIT, keys[i]), "UI_SET_KEYBIT");
    add_axis(fd, ABS_X, 1500, 15);
    add_axis(fd, ABS_Y, 1000, 15);
    add_axis(fd, ABS_MT_SLOT, 4, 0);
    add_axis(fd, ABS_MT_POSITION_X, 1500, 15);
    add_axis(fd, ABS_MT_POSITION_Y, 1000, 15);
    add_axis(fd, ABS_MT_TRACKING_ID, 65535, 0);
}

int main(int argc, char **argv) {
    if (argc != 2 || (strcmp(argv[1], "keyboard") && strcmp(argv[1], "clickpad"))) {
        fputs("usage: input-device keyboard|clickpad\n", stderr);
        return EXIT_FAILURE;
    }
    int keyboard = strcmp(argv[1], "keyboard") == 0;
    int fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
    check(fd, "open /dev/uinput");
    check(ioctl(fd, UI_SET_EVBIT, EV_KEY), "UI_SET_EVBIT");
    if (keyboard) {
        for (unsigned key = 1; key <= KEY_F12; key++)
            check(ioctl(fd, UI_SET_KEYBIT, key), "UI_SET_KEYBIT");
    } else {
        configure_clickpad(fd);
    }
    struct uinput_setup device = {
        .id = {.bustype = BUS_USB, .vendor = 0x1234, .product = 0x5880, .version = 1},

    };
    snprintf(device.name, sizeof(device.name), "Stile Test %s", keyboard ? "Keyboard" : "Clickpad");
    check(ioctl(fd, UI_DEV_SETUP, &device), "UI_DEV_SETUP");
    check(ioctl(fd, UI_DEV_CREATE), "UI_DEV_CREATE");
    char sysname[100];
    check(ioctl(fd, UI_GET_SYSNAME(sizeof(sysname)), sysname), "UI_GET_SYSNAME");
    puts(sysname);
    fflush(stdout);
    pause();
    return 0;
}
