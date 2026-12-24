// SPDX-License-Identifier: GPL-3.0-only
#include "decoder.hpp"

extern "C" {
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libswscale/swscale.h>
}

#include <algorithm>
#include <chrono>
#include <cstring>
#include <stdexcept>

namespace {
constexpr int max_access_unit = 16 * 1024 * 1024;
constexpr int max_width = 4096;
constexpr int max_height = 2160;

AVPixelFormat select_format(AVCodecContext* context, const AVPixelFormat* formats) noexcept {
    for (auto format = formats; *format != AV_PIX_FMT_NONE; ++format)
        if (context->hw_device_ctx && *format == AV_PIX_FMT_D3D11) return *format;
    return avcodec_default_get_format(context, formats);
}
} // namespace

struct Decoder::State {
    AVCodecContext* codec = nullptr;
    AVPacket* packet = nullptr;
    AVFrame* decoded = nullptr;
    AVFrame* downloaded = nullptr;
    SwsContext* scaler = nullptr;

    ~State() {
        sws_freeContext(scaler);
        av_frame_free(&downloaded);
        av_frame_free(&decoded);
        av_packet_free(&packet);
        avcodec_free_context(&codec);
    }

    int drain(std::chrono::steady_clock::time_point start, const std::function<void(DecodedFrame&&)>& output) {
        for (;;) {
            const int result = avcodec_receive_frame(codec, decoded);
            if (result == AVERROR(EAGAIN) || result == AVERROR_EOF) return DR_OK;
            if (result < 0) return DR_NEED_IDR;
            const bool hardware = decoded->format == AV_PIX_FMT_D3D11;
            const AVFrame* source = decoded;
            if (hardware) {
                av_frame_unref(downloaded);
                if (av_hwframe_transfer_data(downloaded, decoded, 0) < 0) return DR_NEED_IDR;
                downloaded->colorspace = decoded->colorspace;
                downloaded->color_range = decoded->color_range;
                source = downloaded;
            }
            const int w = source->width;
            const int h = source->height;
            if (w <= 0 || h <= 0 || w > max_width || h > max_height) return DR_NEED_IDR;
            scaler = sws_getCachedContext(scaler, w, h, static_cast<AVPixelFormat>(source->format),
                                          w, h, AV_PIX_FMT_RGBA, SWS_FAST_BILINEAR, nullptr, nullptr, nullptr);
            if (!scaler) return DR_NEED_IDR;
            const int colorspace = source->colorspace == AVCOL_SPC_SMPTE170M ||
                source->colorspace == AVCOL_SPC_BT470BG ? SWS_CS_ITU601 : SWS_CS_ITU709;
            const auto* coefficients = sws_getCoefficients(colorspace);
            if (sws_setColorspaceDetails(scaler, coefficients, source->color_range == AVCOL_RANGE_JPEG,
                                         coefficients, 1, 0, 1 << 16, 1 << 16) < 0) return DR_NEED_IDR;
            DecodedFrame frame;
            frame.width = static_cast<uint32_t>(w);
            frame.height = static_cast<uint32_t>(h);
            frame.hardware = hardware;
            frame.rgba.resize(static_cast<size_t>(w) * h * 4);
            uint8_t* buffers[4]{frame.rgba.data()};
            const int strides[4]{w * 4};
            if (sws_scale(scaler, source->data, source->linesize, 0, h, buffers, strides) != h)
                return DR_NEED_IDR;
            frame.decode_us = static_cast<uint32_t>(std::chrono::duration_cast<std::chrono::microseconds>(
                std::chrono::steady_clock::now() - start).count());
            output(std::move(frame));
            av_frame_unref(decoded);
        }
    }
};

Decoder::Decoder(int format, int width, int height, bool prefer_hardware) : state_(std::make_unique<State>()) {
    if (width < 1 || height < 1 || width > max_width || height > max_height)
        throw std::runtime_error("Unsupported decoder dimensions");
    const AVCodecID id = (format & VIDEO_FORMAT_H265) ? AV_CODEC_ID_HEVC : AV_CODEC_ID_H264;
    const auto* decoder = avcodec_find_decoder(id);
    if (!decoder) throw std::runtime_error("The selected video decoder is unavailable");
    state_->codec = avcodec_alloc_context3(decoder);
    state_->packet = av_packet_alloc();
    state_->decoded = av_frame_alloc();
    state_->downloaded = av_frame_alloc();
    if (!state_->codec || !state_->packet || !state_->decoded || !state_->downloaded)
        throw std::runtime_error("Cannot allocate the video decoder");
    auto* context = state_->codec;
    context->width = width;
    context->height = height;
    context->max_pixels = max_width * max_height;
    context->flags |= AV_CODEC_FLAG_LOW_DELAY;
    context->thread_count = 2;
    context->thread_type = FF_THREAD_SLICE; // Reordering provides throughput at the cost of latency.
    if (prefer_hardware) {
        AVBufferRef* device = nullptr;
        if (av_hwdevice_ctx_create(&device, AV_HWDEVICE_TYPE_D3D11VA, nullptr, nullptr, 0) >= 0) {
            context->hw_device_ctx = device;
            context->get_format = select_format;
        }
    }
    if (avcodec_open2(context, decoder, nullptr) < 0)
        throw std::runtime_error("Cannot open the selected video decoder");
}

Decoder::~Decoder() = default;

int Decoder::submit(const DECODE_UNIT& unit, const std::function<void(DecodedFrame&&)>& output) {
    if (unit.fullLength <= 0 || unit.fullLength > max_access_unit) return DR_NEED_IDR;
    const auto start = std::chrono::steady_clock::now();
    auto& state = *state_;
    av_packet_unref(state.packet);
    if (av_new_packet(state.packet, unit.fullLength) < 0) return DR_NEED_IDR;
    int position = 0;
    for (const auto* entry = unit.bufferList; entry; entry = entry->next) {
        if (entry->length <= 0 || entry->length > unit.fullLength - position || !entry->data)
            return DR_NEED_IDR;
        std::memcpy(state.packet->data + position, entry->data, static_cast<size_t>(entry->length));
        position += entry->length;
    }
    if (position != unit.fullLength) return DR_NEED_IDR;
    state.packet->pts = static_cast<int64_t>(unit.presentationTimeUs);
    if (unit.frameType == FRAME_TYPE_IDR) state.packet->flags |= AV_PKT_FLAG_KEY;
    int sent = avcodec_send_packet(state.codec, state.packet);
    if (sent == AVERROR(EAGAIN)) {
        if (state.drain(start, output) != DR_OK) return DR_NEED_IDR;
        sent = avcodec_send_packet(state.codec, state.packet);
    }
    if (sent < 0 || state.drain(start, output) != DR_OK) {
        avcodec_flush_buffers(state.codec);
        return DR_NEED_IDR;
    }
    return DR_OK;
}
