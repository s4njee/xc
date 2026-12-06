#include <regex.h>

/* libc's Rust bindings keep the POSIX re_nsub field private. */
size_t xc_regex_subexpressions(const regex_t *re) {
    return re->re_nsub;
}
