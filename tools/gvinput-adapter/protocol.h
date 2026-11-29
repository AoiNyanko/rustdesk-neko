#pragma once

#include <algorithm>
#include <array>
#include <cstddef>
#include <cstdint>
#include <vector>

namespace gvinput {
using Frame = std::array<std::uint8_t, 16>;
using Report = std::array<std::uint8_t, 65>;

enum class Command : std::uint8_t { state = 1, release = 2, quit = 3 };
struct Request {
    Command command = Command::state;
    std::uint8_t buttons = 0;
    int dx = 0;
    int dy = 0;
    int wheel = 0;
};

inline int signed16(const Frame& frame, std::size_t offset) {
    const unsigned value = static_cast<unsigned>(frame[offset]) |
        (static_cast<unsigned>(frame[offset + 1]) << 8);
    return value < 32768 ? static_cast<int>(value) : static_cast<int>(value) - 65536;
}

inline bool decode(const Frame& frame, Request& request) {
    if (frame[0] != 'R' || frame[1] != 'D' || frame[2] != 'G' || frame[3] != 'M' ||
        frame[4] != 1 || frame[5] < 1 || frame[5] > 3 || frame[6] > 31 ||
        frame[7] != 0 || signed16(frame, 14) != 0) {
        return false;
    }
    Request decoded;
    decoded.command = static_cast<Command>(frame[5]);
    decoded.buttons = frame[6];
    decoded.dx = signed16(frame, 8);
    decoded.dy = signed16(frame, 10);
    decoded.wheel = signed16(frame, 12);
    if (decoded.command != Command::state &&
        (decoded.buttons != 0 || decoded.dx != 0 || decoded.dy != 0 || decoded.wheel != 0)) {
        return false;
    }
    request = decoded;
    return true;
}

inline std::vector<Report> reports(const Request& request) {
    std::vector<Report> result;
    if (request.command != Command::state) {
        return result;
    }
    int dx = request.dx;
    int dy = request.dy;
    int wheel = request.wheel;
    do {
        const int x = std::clamp(dx, -127, 127);
        const int y = std::clamp(dy, -127, 127);
        const int w = std::clamp(wheel, -127, 127);
        Report report{};
        report[0] = 0x40;
        report[1] = 5;
        report[2] = 4;
        report[3] = request.buttons;
        report[4] = static_cast<std::uint8_t>(x);
        report[5] = static_cast<std::uint8_t>(y);
        report[6] = static_cast<std::uint8_t>(w);
        result.push_back(report);
        dx -= x;
        dy -= y;
        wheel -= w;
    } while (dx != 0 || dy != 0 || wheel != 0);
    return result;
}

// Validate the complete request before constructing any output reports.
inline bool prepare(const Frame& frame, Request& request, std::vector<Report>& output) {
    output.clear();
    if (!decode(frame, request)) {
        return false;
    }
    output = reports(request);
    return true;
}

inline Frame response(std::uint8_t command, std::uint32_t error, std::uint32_t submitted) {
    Frame frame{ 'R', 'D', 'G', 'A', 1, command, static_cast<std::uint8_t>(error != 0), 0 };
    for (unsigned i = 0; i < 4; ++i) {
        frame[8 + i] = static_cast<std::uint8_t>(error >> (i * 8));
        frame[12 + i] = static_cast<std::uint8_t>(submitted >> (i * 8));
    }
    return frame;
}
} // namespace gvinput
