/* Use the target headers for ioctl numbers and the layout of mtget/mtop.
 * Without Linux, or with the tape feature off (XC_NO_TAPE), no file is a
 * tape device and the tape operations fail with ENOTSUP. */
#if defined(__linux__) && !defined(XC_NO_TAPE)
#include <errno.h>
#include <linux/major.h>
#include <sys/ioctl.h>
#include <sys/mtio.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>

int xc_is_tape_device(int fd) {
    struct stat st;
    struct mtget status;
    if (fstat(fd, &st) < 0 || !S_ISCHR(st.st_mode))
        return 0;
    /* Linux's dedicated SCSI tape major also covers an empty/offline drive. */
    return major(st.st_rdev) == SCSI_TAPE_MAJOR || ioctl(fd, MTIOCGET, &status) == 0;
}

int xc_tape_start_file(int fd) {
    struct mtget status;
    if (ioctl(fd, MTIOCGET, &status) < 0)
        return -1;
    if (status.mt_fileno < 0 || status.mt_blkno != 0) {
        errno = ESPIPE;
        return -1;
    }
    return status.mt_fileno;
}

int xc_tape_seek_file(int fd, int file) {
    struct mtop operation = {.mt_op = MTREW, .mt_count = 1};
    if (ioctl(fd, MTIOCTOP, &operation) < 0)
        return -1;
    if (file != 0) {
        operation.mt_op = MTFSF;
        operation.mt_count = file;
        if (ioctl(fd, MTIOCTOP, &operation) < 0)
            return -1;
    }
    int positioned = xc_tape_start_file(fd);
    if (positioned == file)
        return 0;
    if (positioned >= 0)
        errno = EIO;
    return -1;
}

int xc_tape_block_size(int fd) {
    struct mtget status;
    if (ioctl(fd, MTIOCGET, &status) < 0)
        return -1;
    return (status.mt_dsreg & MT_ST_BLKSIZE_MASK) >> MT_ST_BLKSIZE_SHIFT;
}

int xc_tape_backspace_records(int fd, int count) {
    struct mtop operation = {.mt_op = MTBSR, .mt_count = count};
    return ioctl(fd, MTIOCTOP, &operation);
}
#else
#include <errno.h>

int xc_is_tape_device(int fd) {
    (void)fd;
    return 0;
}

int xc_tape_start_file(int fd) {
    (void)fd;
    errno = ENOTSUP;
    return -1;
}

int xc_tape_seek_file(int fd, int file) {
    (void)fd;
    (void)file;
    errno = ENOTSUP;
    return -1;
}

int xc_tape_block_size(int fd) {
    (void)fd;
    errno = ENOTSUP;
    return -1;
}

int xc_tape_backspace_records(int fd, int count) {
    (void)fd;
    (void)count;
    errno = ENOTSUP;
    return -1;
}
#endif
