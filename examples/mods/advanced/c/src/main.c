#include <stdio.h>
#include "protocol.h"

int main(void) {
    char line[1024];
    while (fgets(line, sizeof line, stdin)) {
        puts(c_reply());
        fflush(stdout);
    }
    return 0;
}
