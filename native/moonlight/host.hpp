// SPDX-License-Identifier: GPL-3.0-only
#pragma once

#include <Limelight.h>
#include <atomic>
#include <functional>
#include <stdexcept>
#include <string>

struct Arguments {
    std::string host;
    int port;
    int width;
    int height;
    int fps;
    int bitrate;
    bool hevc;
    bool hardware;
    bool pair;
};

struct AuthenticationError : std::runtime_error {
    using std::runtime_error::runtime_error;
};

struct NegotiatedStream {
    std::string address;
    std::string version;
    std::string gfe_version;
    std::string rtsp_url;
    int codec_modes = 0;
    STREAM_CONFIGURATION configuration{};
    SERVER_INFORMATION server_info() const;
};

NegotiatedStream negotiate(const Arguments& args, const std::atomic_bool& stop,
                           const std::function<void(const std::string&)>& show_pin);
