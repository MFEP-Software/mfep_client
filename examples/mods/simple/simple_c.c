#include <stdio.h>

int main(void) {
    char line[1024];
    while (fgets(line, sizeof line, stdin)) {
        puts("{\"status\":\"ready\",\"module\":\"simple_c\"}");
        fflush(stdout);
    }
    return 0;
}
