// SPDX-License-Identifier: GPL-3.0-only
#pragma once

#include <Limelight.h>
#include <cstdint>
#include <functional>
#include <memory>
#include <vector>

struct DecodedFrame {
    uint32_t width = 0;
    uint32_t height = 0;
    bool hardware = false;
    uint32_t decode_us = 0;
    std::vector<uint8_t> rgba;
};

class Decoder {
    struct State;
    std::unique_ptr<State> state_;
public:
    Decoder(int format, int width, int height, bool prefer_hardware);
    ~Decoder();
    int submit(const DECODE_UNIT& unit, const std::function<void(DecodedFrame&&)>& output);
};
