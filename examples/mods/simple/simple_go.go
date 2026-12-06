package main

import (
    "bufio"
    "fmt"
    "os"
)

func main() {
    input := bufio.NewScanner(os.Stdin)
    for input.Scan() {
        fmt.Println("{\"status\":\"ready\",\"module\":\"simple_go\"}")
    }
}
