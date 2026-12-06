/*
 * Simulate a Linux tape ioctl and its record-oriented I/O on a /dev/null
 * descriptor. All simulated media are ordinary test files in the working
 * directory. This shim is loaded only into the dedicated fixture children.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mtio.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
#include <unistd.h>

struct medium {
    int backing_plus_one;
    int part;
    int at_mark;
    int mode;
    int edited;
    int file_number;
    size_t written;
};

static struct medium devices[256];

static struct medium *active(int fd) {
    if (fd < 0 || (size_t)fd >= sizeof(devices) / sizeof(devices[0]))
        return NULL;
    return devices[fd].backing_plus_one ? &devices[fd] : NULL;
}

static void trace(int part, const char *operation, long value) {
    int fd = syscall(SYS_openat, AT_FDCWD, "tape-trace", O_WRONLY | O_APPEND | O_CREAT, 0600);
    if (fd < 0)
        _exit(93);
    char line[96];
    int n = snprintf(line, sizeof(line), "%d %s %ld\n", part, operation, value);
    if (syscall(SYS_write, fd, line, n) != n)
        _exit(94);
    syscall(SYS_close, fd);
}

static long number_from_env(const char *key, long fallback) {
    const char *text = getenv(key);
    return text ? strtol(text, NULL, 10) : fallback;
}

static int selected_part(void) {
    int fd = syscall(SYS_openat, AT_FDCWD, "active-part", O_RDONLY, 0);
    if (fd < 0)
        return 1;
    char part[12] = {0};
    if (syscall(SYS_read, fd, part, sizeof(part) - 1) < 1)
        _exit(95);
    syscall(SYS_close, fd);
    return atoi(part);
}

int ioctl(int fd, unsigned long request, ...) {
    va_list args;
    va_start(args, request);
    void *argument = va_arg(args, void *);
    va_end(args);
    if (request == MTIOCGET && fd >= 3 && fd < 256) {
        struct stat st;
        if (fstat(fd, &st) == 0 && S_ISCHR(st.st_mode)
            && major(st.st_rdev) == 1 && minor(st.st_rdev) == 3) {
            if (!active(fd)) {
                char name[32];
                int part = selected_part();
                snprintf(name, sizeof(name), "medium%d.tar", part);
                int mode = fcntl(fd, F_GETFL) & O_ACCMODE;
                int flags = mode == O_RDONLY ? O_RDONLY : mode | O_CREAT;
                if (mode != O_RDONLY && !getenv("XC_TEST_TAPE_EDIT"))
                    flags |= O_TRUNC;
                int backing = syscall(SYS_openat, AT_FDCWD, name, flags, 0600);
                if (backing < 0)
                    return -1;
                devices[fd] = (struct medium){
                    .backing_plus_one = backing + 1, .part = part, .mode = mode,
                    .file_number = number_from_env("XC_TEST_TAPE_FILE_NUMBER", 0),
                };
                trace(part, "open", mode);
            }
            memset(argument, 0, sizeof(struct mtget));
            ((struct mtget *)argument)->mt_dsreg =
                number_from_env("XC_TEST_TAPE_FIXED_BLOCK", 0) << MT_ST_BLKSIZE_SHIFT;
            ((struct mtget *)argument)->mt_fileno = devices[fd].file_number;
            return 0;
        }
    }
    struct medium *medium = active(fd);
    if (medium && request == MTIOCTOP) {
        const struct mtop *op = argument;
        if (op->mt_op == MTBSR && op->mt_count > 0 && medium->mode == O_RDWR) {
            trace(medium->part, "backspace-record", op->mt_count);
            if (getenv("XC_TEST_TAPE_REFUSE_POSITION")) {
                errno = EIO;
                return -1;
            }
            long fixed = number_from_env("XC_TEST_TAPE_FIXED_BLOCK", 0);
            off_t unit = fixed ? fixed : number_from_env("XC_TEST_TAPE_RECORD", 10240);
            off_t backed = syscall(SYS_lseek, medium->backing_plus_one - 1, -unit * op->mt_count, SEEK_CUR);
            if (backed < 0)
                return -1;
            medium->edited = 1;
            return 0;
        }
        if (medium->mode != O_RDWR)
            _exit(96);
        if (op->mt_op == MTFSF && op->mt_count > 0) {
            trace(medium->part, "space-file", op->mt_count);
            medium->file_number = op->mt_count;
            if (getenv("XC_TEST_TAPE_WRONG_FILE"))
                medium->file_number--;
            return 0;
        }
        if (op->mt_op != MTREW || op->mt_count != 1)
            _exit(96);
        trace(medium->part, "rewind", op->mt_count);
        if (getenv("XC_TEST_TAPE_REFUSE_POSITION")) {
            errno = EIO;
            return -1;
        }
        if (medium->at_mark)
            medium->edited = 1;
        medium->at_mark = 0;
        medium->file_number = 0;
        if (medium->written && getenv("XC_TEST_TAPE_CORRUPT")) {
            char byte = '*';
            if (syscall(SYS_pwrite64, medium->backing_plus_one - 1, &byte, 1, 512) != 1)
                _exit(97);
        }
        return syscall(SYS_lseek, medium->backing_plus_one - 1, 0, SEEK_SET) < 0 ? -1 : 0;
    }
    return syscall(SYS_ioctl, fd, request, argument);
}

ssize_t read(int fd, void *data, size_t size) {
    struct medium *medium = active(fd);
    if (!medium)
        return syscall(SYS_read, fd, data, size);
    if (medium->at_mark)
        _exit(98);
    trace(medium->part, "read", size);
    if ((long)size != number_from_env("XC_TEST_TAPE_RECORD", 10240)) {
        errno = ENOMEM;
        return -1;
    }
    ssize_t n = syscall(SYS_read, medium->backing_plus_one - 1, data, size);
    if (n == 0) {
        medium->at_mark = 1;
        medium->file_number++;
        trace(medium->part, "filemark", 0);
    }
    return n;
}

ssize_t write(int fd, const void *data, size_t size) {
    struct medium *medium = active(fd);
    if (!medium)
        return syscall(SYS_write, fd, data, size);
    trace(medium->part, "write", size);
    if ((long)size != number_from_env("XC_TEST_TAPE_RECORD", 10240)) {
        errno = EINVAL;
        return -1;
    }
    if (medium->edited) {
        int backing = medium->backing_plus_one - 1;
        off_t position = syscall(SYS_lseek, backing, 0, SEEK_CUR);
        if (position < 0 || ftruncate(backing, position) < 0)
            _exit(99);
        medium->edited = 0;
    }
    long capacity = number_from_env("XC_TEST_TAPE_CAPACITY", 0);
    if (medium->part == 1 && capacity && medium->written + size > (size_t)capacity) {
        trace(medium->part, "full", ENOSPC);
        errno = ENOSPC;
        return -1;
    }
    ssize_t n = syscall(SYS_write, medium->backing_plus_one - 1, data, size);
    if (n > 0)
        medium->written += n;
    return n;
}

off_t lseek(int fd, off_t offset, int whence) {
    struct medium *medium = active(fd);
    if (!medium)
        return syscall(SYS_lseek, fd, offset, whence);
    trace(medium->part, "seek", offset);
    errno = ESPIPE;
    return -1;
}

off64_t lseek64(int fd, off64_t offset, int whence) {
    return lseek(fd, offset, whence);
}

int close(int fd) {
    struct medium *medium = active(fd);
    if (!medium)
        return syscall(SYS_close, fd);
    trace(medium->part, "close", 0);
    syscall(SYS_close, medium->backing_plus_one - 1);
    memset(medium, 0, sizeof(*medium));
    int result = syscall(SYS_close, fd);
    if (result == 0 && getenv("XC_TEST_TAPE_CLOSE_ERROR")) {
        errno = EIO;
        return -1;
    }
    return result;
}
