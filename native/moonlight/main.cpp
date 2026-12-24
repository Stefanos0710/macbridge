// SPDX-License-Identifier: GPL-3.0-only
#include "decoder.hpp"
#include "host.hpp"

#include <windows.h>
#include <curl/curl.h>
#include <array>
#include <charconv>
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <deque>
#include <fstream>
#include <mutex>
#include <optional>
#include <sstream>
#include <thread>

namespace {
using namespace std::chrono_literals;
using Clock = std::chrono::steady_clock;
constexpr uint32_t unavailable = UINT32_MAX;

int number(std::string_view text, int min, int max) {
    int result = 0;
    auto [end, ec] = std::from_chars(text.data(), text.data() + text.size(), result);
    if (ec != std::errc{} || end != text.data() + text.size() || result < min || result > max)
        throw std::runtime_error("Invalid Moonlight configuration");
    return result;
}

Arguments parse(int argc, char** argv) {
    if (argc != 11 || std::string_view(argv[1]) != "stream")
        throw std::runtime_error("Expected stream host port width height fps bitrate codec decoder pairing");
    std::string host(argv[2]);
    if (host.empty() || host.size() > 253 ||
        host.find_first_not_of("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._:-") != std::string::npos)
        throw std::runtime_error("Invalid Sunshine host");
    const std::string_view codec(argv[8]), decoder(argv[9]), pair(argv[10]);
    if ((codec != "hevc" && codec != "h264") || (decoder != "hardware" && decoder != "software") ||
        (pair != "pair" && pair != "paired-only")) throw std::runtime_error("Invalid Moonlight preferences");
    return {host, number(argv[3], 6, 65535), number(argv[4], 1, 4096), number(argv[5], 1, 2160),
        number(argv[6], 30, 120), number(argv[7], 2000, 150000),
        codec == "hevc", decoder == "hardware", pair == "pair"};
}

bool write_bytes(const void* bytes, size_t count) noexcept {
    DWORD written = 0;
    return WriteFile(GetStdHandle(STD_OUTPUT_HANDLE), bytes, static_cast<DWORD>(count), &written, nullptr)
        && written == count;
}

bool write_header(char kind, uint32_t size) noexcept {
    return write_bytes(&kind, 1) && write_bytes(&size, sizeof(size));
}

// Only this thread writes stdout. The producer replaces an obsolete decoded
// frame without blocking the Moonlight decoder on a slow reader.
class Output {
    std::mutex mutex_;
    std::condition_variable ready_;
    std::deque<std::pair<char, std::string>> signals_;
    std::optional<DecodedFrame> latest_;
    bool finished_ = false;
    std::thread writer_;
    std::atomic_bool& stop_;
    void write_loop() noexcept {
        uint32_t serial = 0;
        for (;;) {
            std::unique_lock lock(mutex_);
            ready_.wait(lock, [&] { return finished_ || !signals_.empty() || latest_; });
            bool ok = false;
            if (!signals_.empty()) {
                auto [kind, data] = std::move(signals_.front());
                signals_.pop_front();
                lock.unlock();
                ok = write_header(kind, static_cast<uint32_t>(data.size())) && write_bytes(data.data(), data.size());
            } else if (latest_) {
                auto frame = std::move(*latest_);
                latest_.reset();
                lock.unlock();
                const std::array<uint32_t, 3> header{frame.width, frame.height, ++serial};
                ok = write_header('F', static_cast<uint32_t>(sizeof(header) + frame.rgba.size()))
                    && write_bytes(header.data(), sizeof(header)) && write_bytes(frame.rgba.data(), frame.rgba.size());
            } else {
                break;
            }
            if (!ok) { stop_ = true; break; }
        }
    }
public:
    std::atomic_uint32_t dropped{0};
    explicit Output(std::atomic_bool& stop) : stop_(stop) {
        writer_ = std::thread([this] { write_loop(); });
    }
    ~Output() {
        {
            std::lock_guard lock(mutex_);
            finished_ = true;
        }
        ready_.notify_one();
        writer_.join();
    }
    void signal(char kind, std::string payload) {
        std::lock_guard lock(mutex_);
        if (signals_.size() >= 8) { stop_ = true; return; }
        signals_.emplace_back(kind, std::move(payload));
        ready_.notify_one();
    }
    void frame(DecodedFrame&& frame) {
        std::lock_guard lock(mutex_);
        if (latest_) ++dropped;
        latest_ = std::move(frame);
        ready_.notify_one();
    }
};

struct Runtime {
    std::atomic_bool stop{false};
    std::atomic_bool starting{false};
    std::atomic_bool failed{false};
    std::atomic_uint32_t quality{0};
    std::atomic_bool hardware{false};
    std::atomic_uint32_t bytes{0}, frames{0}, decode_us{0};
    std::unique_ptr<Decoder> decoder;
    Output output{stop};
    bool prefer_hardware = false;
    uint8_t buttons = 0;
    std::mutex input_mutex;
    std::deque<std::string> input;
    std::condition_variable input_ready;

    void request_stop() noexcept {
        stop = true;
        if (starting) LiInterruptConnection();
        input_ready.notify_one();
    }
    void read_input() noexcept {
        try {
            const auto pipe = GetStdHandle(STD_INPUT_HANDLE);
            std::string pending;
            while (!stop) {
                DWORD available = 0;
                if (!PeekNamedPipe(pipe, nullptr, 0, nullptr, &available, nullptr)) break;
                if (!available) { std::this_thread::sleep_for(2ms); continue; }
                char buffer[4096];
                DWORD count = 0;
                if (!ReadFile(pipe, buffer, std::min<DWORD>(available, sizeof(buffer)), &count, nullptr) || !count) break;
                pending.append(buffer, count);
                size_t newline;
                while ((newline = pending.find('\n')) != std::string::npos) {
                    auto line = pending.substr(0, newline);
                    pending.erase(0, newline + 1);
                    if (line == "q") { request_stop(); return; }
                    std::lock_guard lock(input_mutex);
                    if (input.size() >= 512 || line.size() > 2050) throw std::runtime_error("Input overflow");
                    input.push_back(std::move(line));
                    input_ready.notify_one();
                }
                if (pending.size() > 2050) break;
            }
        } catch (...) { failed = true; }
        request_stop();
    }

    bool send_input(const std::string& line) {
        std::istringstream reader(line);
        char type = 0;
        reader >> type;
        if (type == 'p') {
            int x, y, mask, w, h;
            if (!(reader >> x >> y >> mask >> w >> h) || w < 1 || h < 1 || w > 4096 || h > 2160 ||
                x < 0 || y < 0 || x >= w || y >= h || mask < 0 || mask > 31) return false;
            if (LiSendMousePositionEvent(static_cast<short>(x), static_cast<short>(y),
                                        static_cast<short>(w), static_cast<short>(h)) != 0) return false;
            for (int bit = 0; bit < 3; ++bit) {
                const int flag = 1 << bit;
                if ((buttons ^ mask) & flag) {
                    const char action = (mask & flag) ? BUTTON_ACTION_PRESS : BUTTON_ACTION_RELEASE;
                    if (LiSendMouseButtonEvent(action, bit + 1) != 0) return false;
                }
            }
            buttons = static_cast<uint8_t>(mask & 7);
            if (mask & 8) return LiSendScrollEvent(1) == 0;
            if (mask & 16) return LiSendScrollEvent(-1) == 0;
            return true;
        }
        if (type == 'k') {
            int code, action, modifiers;
            if (!(reader >> code >> action >> modifiers) || code < 1 || code > 255 ||
                (action != KEY_ACTION_DOWN && action != KEY_ACTION_UP) || modifiers < 0 || modifiers > 31) return false;
            return LiSendKeyboardEvent(static_cast<short>(code), static_cast<char>(action),
                                       static_cast<char>(modifiers)) == 0;
        }
        if (type == 't') {
            std::string data;
            if (!(reader >> data) || data.size() % 2 != 0 || data.size() > 2048) return false;
            std::string text;
            text.reserve(data.size() / 2);
            for (size_t i = 0; i < data.size(); i += 2) {
                int value = 0;
                auto [end, ec] = std::from_chars(data.data() + i, data.data() + i + 2, value, 16);
                if (ec != std::errc{} || end != data.data() + i + 2) return false;
                text.push_back(static_cast<char>(value));
            }
            return LiSendUtf8TextEvent(text.data(), static_cast<unsigned>(text.size())) == 0;
        }
        return false;
    }

    void process_input() {
        auto last = Clock::now();
        while (!stop) {
            std::unique_lock lock(input_mutex);
            input_ready.wait_for(lock, 100ms, [&] { return stop || !input.empty(); });
            if (stop) break;
            if (!input.empty()) {
                auto line = std::move(input.front());
                input.pop_front();
                lock.unlock();
                if (!send_input(line)) throw std::runtime_error("Moonlight rejected a keyboard or mouse event");
            } else {
                lock.unlock();
            }
            auto now = Clock::now();
            if (now - last >= 1s) {
                uint32_t rtt = unavailable, variance = 0;
                if (!LiGetEstimatedRttInfo(&rtt, &variance)) rtt = unavailable;
                const std::array<uint32_t, 7> stats{
                    static_cast<uint32_t>(std::chrono::duration_cast<std::chrono::milliseconds>(now - last).count()),
                    rtt, frames.exchange(0), bytes.exchange(0), decode_us.exchange(0), output.dropped.load(),
                    quality.load() | static_cast<uint32_t>(hardware.load())};
                output.signal('S', std::string(reinterpret_cast<const char*>(stats.data()), sizeof(stats)));
                last = now;
            }
        }
    }
};

// moonlight-common-c allows one connection per process. The pointer is set
// before LiStartConnection and cleared only after all callbacks have stopped.
Runtime* active = nullptr;

int setup(int format, int width, int height, int, void*, int) noexcept {
    try {
        active->decoder = std::make_unique<Decoder>(format, width, height, active->prefer_hardware);
        return 0;
    } catch (...) { return -1; }
}

int submit(PDECODE_UNIT unit) noexcept {
    try {
        if (active->stop) return DR_OK;
        if (unit->fullLength > 0) active->bytes += static_cast<uint32_t>(unit->fullLength);
        return active->decoder->submit(*unit, [](DecodedFrame&& frame) {
            active->hardware = frame.hardware;
            ++active->frames;
            active->decode_us += frame.decode_us;
            active->output.frame(std::move(frame));
        });
    } catch (...) {
        active->failed = true;
        active->stop = true;
        return DR_NEED_IDR;
    }
}

void cleanup() noexcept { active->decoder.reset(); }
void terminated(int) noexcept { active->failed = true; active->stop = true; active->input_ready.notify_one(); }
void quality(int status) noexcept { active->quality = status == CONN_STATUS_POOR ? 6u : 2u; }
void quiet_log(const char*, ...) noexcept {}

struct Connection {
    bool started = false;
    ~Connection() {
        if (started) LiStopConnection();
        active = nullptr;
    }
};

void stream(Runtime& runtime, const Arguments& args) {
    runtime.prefer_hardware = args.hardware;
    auto negotiated = negotiate(args, runtime.stop, [&](const std::string& pin) { runtime.output.signal('P', pin); });
    if (runtime.stop) return;
    auto info = negotiated.server_info();
    DECODER_RENDERER_CALLBACKS video{};
    LiInitializeVideoCallbacks(&video);
    video.setup = setup;
    video.cleanup = cleanup;
    video.submitDecodeUnit = submit;
    CONNECTION_LISTENER_CALLBACKS listener{};
    LiInitializeConnectionCallbacks(&listener);
    listener.connectionTerminated = terminated;
    listener.connectionStatusUpdate = quality;
    Connection connection;
    active = &runtime;
    runtime.starting = true;
    const auto result = LiStartConnection(&info, &negotiated.configuration, &listener, &video,
                                         nullptr, nullptr, 0, nullptr, 0);
    runtime.starting = false;
    if (result != 0) throw std::runtime_error("Moonlight could not start the video session (code " + std::to_string(result) + ")");
    connection.started = true;
    runtime.process_input();
    if (runtime.failed) throw std::runtime_error("The Sunshine stream ended unexpectedly");
}

// A single Annex B access unit exercises the same decoder and frame transport
// as streaming, without requiring a network host or a pairing identity.
void decode_test(Runtime& runtime, int argc, char** argv) {
    if (argc != 7) throw std::runtime_error("Expected decode-test codec decoder file width height");
    const std::string_view codec(argv[2]), decoder(argv[3]);
    if ((codec != "hevc" && codec != "h264") || (decoder != "hardware" && decoder != "software"))
        throw std::runtime_error("Invalid decoder test configuration");
    std::ifstream input(argv[4], std::ios::binary | std::ios::ate);
    if (!input || input.tellg() <= 0 || input.tellg() > 16 * 1024 * 1024)
        throw std::runtime_error("Invalid decoder fixture");
    std::string bytes(static_cast<size_t>(input.tellg()), '\0');
    input.seekg(0);
    if (!input.read(bytes.data(), static_cast<std::streamsize>(bytes.size())))
        throw std::runtime_error("Cannot read decoder fixture");
    LENTRY entry{};
    entry.data = bytes.data();
    entry.length = static_cast<int>(bytes.size());
    DECODE_UNIT unit{};
    unit.fullLength = entry.length;
    unit.frameType = FRAME_TYPE_IDR;
    unit.bufferList = &entry;
    Decoder video(codec == "hevc" ? VIDEO_FORMAT_H265 : VIDEO_FORMAT_H264,
                  number(argv[5], 1, 4096), number(argv[6], 1, 2160), decoder == "hardware");
    bool decoded = false;
    const auto result = video.submit(unit, [&](DecodedFrame&& frame) {
        decoded = true;
        runtime.output.signal('D', frame.hardware ? "hardware" : "software");
        runtime.output.frame(std::move(frame));
    });
    if (result != DR_OK || !decoded) throw std::runtime_error("Decoder did not produce the test frame");
}
} // namespace

int main(int argc, char** argv) {
    LiSetLoggingCallback(quiet_log);
    if (curl_global_init(CURL_GLOBAL_DEFAULT) != CURLE_OK) return 1;
    struct CurlCleanup { ~CurlCleanup() { curl_global_cleanup(); } } curl_cleanup;
    Runtime runtime;
    runtime.output.signal('H', std::string(1, '\1'));
    std::thread reader;
    int exit_code = 0;
    try {
        if (argc > 1 && std::string_view(argv[1]) == "decode-test") {
            decode_test(runtime, argc, argv);
        } else {
            const auto args = parse(argc, argv);
            reader = std::thread([&] { runtime.read_input(); });
            stream(runtime, args);
        }
    } catch (const AuthenticationError& error) {
        runtime.output.signal('A', error.what());
        exit_code = 2;
    } catch (const std::exception& error) {
        // Only fixed diagnostics and numeric codes may reach the caller.
        // Filesystem errors can contain private paths, so redact those.
        runtime.output.signal('E', dynamic_cast<const std::system_error*>(&error)
            ? "Moonlight could not access local pairing storage" : error.what());
        exit_code = 1;
    }
    runtime.stop = true;
    if (reader.joinable()) reader.join();
    return exit_code;
}
