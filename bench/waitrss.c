/* Run a command from a small address space so wait4() does not include
   the Python harness's pre-exec RSS in the measured child peak. */
#define _DEFAULT_SOURCE
#include <errno.h>
#include <stdio.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc < 3) {
        fputs("usage: waitrss STATS EXECUTABLE [ARG...]\n", stderr);
        return 125;
    }

    struct timespec start, end;
    if (clock_gettime(CLOCK_MONOTONIC, &start) != 0) {
        perror("clock_gettime");
        return 125;
    }
    pid_t child = fork();
    if (child == 0) {
        execv(argv[2], &argv[2]);
        perror("execv");
        _exit(127);
    }
    if (child < 0) {
        perror("fork");
        return 125;
    }

    int status;
    struct rusage usage;
    while (wait4(child, &status, 0, &usage) < 0) {
        if (errno == EINTR)
            continue;
        perror("wait4");
        return 125;
    }
    if (clock_gettime(CLOCK_MONOTONIC, &end) != 0) {
        perror("clock_gettime");
        return 125;
    }
    FILE *stats = fopen(argv[1], "w");
    if (!stats) {
        perror("creating resource report");
        return 125;
    }
    double elapsed = (double) (end.tv_sec - start.tv_sec)
        + (double) (end.tv_nsec - start.tv_nsec) / 1e9;
    int written = fprintf(stats, "%.9f %ld\n", elapsed, usage.ru_maxrss);
    if (fclose(stats) != 0 || written < 0) {
        perror("writing resource report");
        return 125;
    }
    return WIFEXITED(status) ? WEXITSTATUS(status) :
        WIFSIGNALED(status) ? 128 + WTERMSIG(status) : 125;
}
