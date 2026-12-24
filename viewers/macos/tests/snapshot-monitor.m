#import <AppKit/AppKit.h>
#include <signal.h>
#include <stdio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc != 3) {
        fprintf(stderr, "usage: snapshot-monitor APP FOLDER\n");
        return 2;
    }
    pid_t child = fork();
    if (child < 0) return 2;
    if (child == 0) {
        execl(argv[1], argv[1], "--no-cache", argv[2], (char *)NULL);
        _exit(127);
    }
    int status = 0;
    time_t deadline = time(NULL) + 20;
    @autoreleasepool {
        NSWorkspace *workspace = [NSWorkspace sharedWorkspace];
        for (;;) {
            pid_t ended = waitpid(child, &status, WNOHANG);
            if (ended == child) break;
            if (ended < 0) return 2;
            if (workspace.frontmostApplication.processIdentifier == child) {
                fprintf(stderr, "snapshot became the foreground application\n");
                kill(child, SIGTERM);
                waitpid(child, &status, 0);
                return 3;
            }
            if (time(NULL) >= deadline) {
                fprintf(stderr, "snapshot did not finish within 20 seconds\n");
                kill(child, SIGTERM);
                waitpid(child, &status, 0);
                return 4;
            }
            usleep(10000);
        }
    }
    if (!WIFEXITED(status)) return 1;
    if (WEXITSTATUS(status) != 0) return WEXITSTATUS(status);
    puts("PASS: snapshot completed without becoming the foreground application");
    return 0;
}
