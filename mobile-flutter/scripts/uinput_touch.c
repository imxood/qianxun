// qxtouch: uinput virtual touchscreen for adb-driven taps on MIUI.
// Bypasses InputManagerService.injectInputEvent (which MIUI gates behind
// persist.security.adbinput) by emitting events from a kernel input device.
//
// protocol B (ABS_MT_SLOT + ABS_MT_TRACKING_ID)
//
// usage: read lines from stdin:
//   tap X Y
//   swipe X1 Y1 X2 Y2 [MS]
//   down X Y
//   move X Y
//   up
// replies "OK" / "ERR ..."

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <errno.h>
#include <linux/uinput.h>
#include <linux/input.h>
#include <sys/ioctl.h>
#include <time.h>

#define ABS_X_MAX 1079
#define ABS_Y_MAX 2399

static int fd = -1;
static int next_slot = 0;

static void emit(int type, int code, int value) {
  struct input_event ev;
  memset(&ev, 0, sizeof(ev));
  ev.type = (unsigned short)type;
  ev.code = (unsigned short)code;
  ev.value = value;
  if (write(fd, &ev, sizeof(ev)) != (ssize_t)sizeof(ev)) {
    fprintf(stderr, "write failed: %s\n", strerror(errno));
  }
}

static void qx_sync() { emit(EV_SYN, SYN_REPORT, 0); }

static void sleep_ms(int ms) {
  struct timespec ts;
  ts.tv_sec = ms / 1000;
  ts.tv_nsec = (long)(ms % 1000) * 1000000L;
  nanosleep(&ts, NULL);
}

static int setup() {
  fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
  if (fd < 0) {
    fprintf(stderr, "open /dev/uinput failed: %s\n", strerror(errno));
    return -1;
  }
  if (ioctl(fd, UI_SET_EVBIT, EV_KEY) < 0 ||
      ioctl(fd, UI_SET_EVBIT, EV_ABS) < 0 ||
      ioctl(fd, UI_SET_EVBIT, EV_SYN) < 0) {
    fprintf(stderr, "UI_SET_EVBIT failed: %s\n", strerror(errno));
    return -1;
  }
  if (ioctl(fd, UI_SET_KEYBIT, BTN_TOUCH) < 0) {
    fprintf(stderr, "UI_SET_KEYBIT failed: %s\n", strerror(errno));
    return -1;
  }
  if (ioctl(fd, UI_SET_ABSBIT, ABS_MT_SLOT) < 0 ||
      ioctl(fd, UI_SET_ABSBIT, ABS_MT_POSITION_X) < 0 ||
      ioctl(fd, UI_SET_ABSBIT, ABS_MT_POSITION_Y) < 0 ||
      ioctl(fd, UI_SET_ABSBIT, ABS_MT_TRACKING_ID) < 0 ||
      ioctl(fd, UI_SET_ABSBIT, ABS_MT_PRESSURE) < 0) {
    fprintf(stderr, "UI_SET_ABSBIT failed: %s\n", strerror(errno));
    return -1;
  }
  // Mark as direct pointer device so Android treats it as a touchscreen.
  if (ioctl(fd, UI_SET_PROPBIT, INPUT_PROP_DIRECT) < 0) {
    fprintf(stderr, "UI_SET_PROPBIT failed: %s\n", strerror(errno));
  }

  struct uinput_user_dev dev;
  memset(&dev, 0, sizeof(dev));
  snprintf(dev.name, sizeof(dev.name), "qx-touch");
  dev.id.bustype = BUS_VIRTUAL;
  dev.id.vendor = 0x18d1;
  dev.id.product = 0x4d42;
  dev.id.version = 1;
  dev.ff_effects_max = 0;
  dev.absmax[ABS_MT_POSITION_X] = ABS_X_MAX;
  dev.absmin[ABS_MT_POSITION_X] = 0;
  dev.absmax[ABS_MT_POSITION_Y] = ABS_Y_MAX;
  dev.absmin[ABS_MT_POSITION_Y] = 0;
  dev.absmax[ABS_MT_TRACKING_ID] = 65535;
  dev.absmin[ABS_MT_TRACKING_ID] = 0;
  if (write(fd, &dev, sizeof(dev)) < 0) {
    fprintf(stderr, "write uinput_user_dev failed: %s\n", strerror(errno));
    return -1;
  }
  if (ioctl(fd, UI_DEV_CREATE) < 0) {
    fprintf(stderr, "UI_DEV_CREATE failed: %s\n", strerror(errno));
    return -1;
  }
  sleep_ms(600); // let InputReader pick up the new device
  return 0;
}

static void touch_down(int x, int y) {
  next_slot = (next_slot + 1) & 0xffff;
  emit(EV_ABS, ABS_MT_SLOT, 0);
  emit(EV_ABS, ABS_MT_TRACKING_ID, next_slot);
  emit(EV_ABS, ABS_MT_POSITION_X, x);
  emit(EV_ABS, ABS_MT_POSITION_Y, y);
  emit(EV_ABS, ABS_MT_PRESSURE, 50);
  emit(EV_KEY, BTN_TOUCH, 1);
  qx_sync();
}

static void touch_move(int x, int y) {
  emit(EV_ABS, ABS_MT_SLOT, 0);
  emit(EV_ABS, ABS_MT_POSITION_X, x);
  emit(EV_ABS, ABS_MT_POSITION_Y, y);
  emit(EV_ABS, ABS_MT_PRESSURE, 50);
  qx_sync();
}

static void touch_up() {
  emit(EV_KEY, BTN_TOUCH, 0);
  emit(EV_ABS, ABS_MT_TRACKING_ID, -1);
  qx_sync();
}

static int clampi(int v, int lo, int hi) {
  if (v < lo) return lo;
  if (v > hi) return hi;
  return v;
}

int main(void) {
  if (setup() != 0) {
    printf("ERR setup\n");
    fflush(stdout);
    return 1;
  }
  printf("READY\n");
  fflush(stdout);

  char line[256];
  while (fgets(line, sizeof(line), stdin)) {
    char cmd[32];
    int a = 0, b = 0, c = 0, d = 0, e = 0;
    int n = sscanf(line, "%31s %d %d %d %d %d", cmd, &a, &b, &c, &d, &e);
    if (n < 1) continue;
    if (strcmp(cmd, "tap") == 0 && n >= 3) {
      int x = clampi(a, 0, ABS_X_MAX), y = clampi(b, 0, ABS_Y_MAX);
      touch_down(x, y);
      sleep_ms(80);
      touch_up();
      sleep_ms(120);
      printf("OK tap %d %d\n", x, y);
    } else if (strcmp(cmd, "down") == 0 && n >= 3) {
      touch_down(clampi(a, 0, ABS_X_MAX), clampi(b, 0, ABS_Y_MAX));
      printf("OK down\n");
    } else if (strcmp(cmd, "move") == 0 && n >= 3) {
      touch_move(clampi(a, 0, ABS_X_MAX), clampi(b, 0, ABS_Y_MAX));
      printf("OK move\n");
    } else if (strcmp(cmd, "up") == 0) {
      touch_up();
      printf("OK up\n");
    } else if (strcmp(cmd, "swipe") == 0 && n >= 5) {
      int ms = (n >= 6 && e > 0) ? e : 300;
      int x1 = clampi(a, 0, ABS_X_MAX), y1 = clampi(b, 0, ABS_Y_MAX);
      int x2 = clampi(c, 0, ABS_X_MAX), y2 = clampi(d, 0, ABS_Y_MAX);
      int dur = ms;
      touch_down(x1, y1);
      int steps = 12;
      for (int i = 1; i <= steps; i++) {
        sleep_ms(dur / steps);
        touch_move(x1 + (x2 - x1) * i / steps, y1 + (y2 - y1) * i / steps);
      }
      touch_up();
      printf("OK swipe\n");
    } else {
      printf("ERR unknown\n");
    }
    fflush(stdout);
  }
  touch_up();
  ioctl(fd, UI_DEV_DESTROY);
  close(fd);
  return 0;
}
