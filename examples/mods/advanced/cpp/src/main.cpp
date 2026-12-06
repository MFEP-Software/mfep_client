#include <iostream>
#include <string>
#include "protocol.hh"

int main() {
    std::string line;
    while (std::getline(std::cin, line)) {
        std::cout << cpp_reply() << std::endl;
    }
}
