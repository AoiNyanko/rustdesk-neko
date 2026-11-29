#include "protocol.h"

#include <cstdio>
#include <cstdlib>

namespace {
void require(bool condition) {
    if (!condition) {
        std::fputs("protocol test failed\n", stderr);
        std::exit(1);
    }
}

gvinput::Frame state_frame() {
    return { 'R', 'D', 'G', 'M', 1, 1, 21, 0, 0, 128, 255, 127, 128, 0, 0, 0 };
}

int signed8(std::uint8_t value) {
    return value < 128 ? static_cast<int>(value) : static_cast<int>(value) - 256;
}

void chunk_totals_and_buttons() {
    gvinput::Request request;
    std::vector<gvinput::Report> output;
    require(gvinput::prepare(state_frame(), request, output));
    int x = 0;
    int y = 0;
    int wheel = 0;
    for (const auto& report : output) {
        require(report[0] == 0x40 && report[1] == 5 && report[2] == 4 && report[3] == 21);
        for (std::size_t i = 4; i <= 6; ++i) {
            require(signed8(report[i]) >= -127 && signed8(report[i]) <= 127);
        }
        for (std::size_t i = 7; i < report.size(); ++i) {
            require(report[i] == 0);
        }
        x += signed8(report[4]);
        y += signed8(report[5]);
        wheel += signed8(report[6]);
    }
    require(x == -32768 && y == 32767 && wheel == 128);
}

void reject_pan_before_output() {
    auto frame = state_frame();
    frame[14] = 1;
    gvinput::Request request;
    std::vector<gvinput::Report> output(1);
    require(!gvinput::prepare(frame, request, output) && output.empty());
}

void framing_validation() {
    const auto valid = state_frame();
    gvinput::Request request;
    for (const std::size_t offset : { std::size_t{0}, std::size_t{4}, std::size_t{5},
                                    std::size_t{6}, std::size_t{7} }) {
        auto frame = valid;
        frame[offset] = 255;
        require(!gvinput::decode(frame, request));
    }
    for (const std::uint8_t command : { std::uint8_t{2}, std::uint8_t{3} }) {
        auto frame = valid;
        frame[5] = command;
        require(!gvinput::decode(frame, request));
        for (std::size_t i = 6; i < frame.size(); ++i) {
            frame[i] = 0;
        }
        require(gvinput::decode(frame, request));
    }
    const auto ack = gvinput::response(1, 0x12345678, 0x01020304);
    require(ack[3] == 'A' && ack[4] == 1 && ack[5] == 1 && ack[6] == 1 && ack[7] == 0);
    require(ack[8] == 0x78 && ack[11] == 0x12 && ack[12] == 4 && ack[15] == 1);
}
} // namespace

int main() {
    chunk_totals_and_buttons();
    reject_pan_before_output();
    framing_validation();
    std::puts("3 protocol tests passed (no device I/O)");
}
