#include <iostream>
#include <string>

int main() {
    std::string line;
    while (std::getline(std::cin, line)) {
        std::cout << "{\"status\":\"ready\",\"module\":\"simple_cpp\"}" << std::endl;
    }
}
