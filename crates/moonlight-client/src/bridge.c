#include <Limelight.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

struct xscc_moonlight_launch {
    const char* host;
    const char* app_version;
    const char* gfe_version;
    const char* rtsp_url;
    int codec_modes;
    int width;
    int height;
    int fps;
    int bitrate_kbps;
    uint8_t input_key[16];
    uint8_t input_iv[16];
};

struct xscc_moonlight_opus_format {
    uint32_t sample_rate;
    uint32_t samples_per_frame;
    uint8_t channels;
    uint8_t streams;
    uint8_t coupled_streams;
    uint8_t mapping[8];
};

struct xscc_moonlight_audio_sink {
    void* context;
    void (*configure)(void*, const struct xscc_moonlight_opus_format*);
    void (*packet)(void*, const uint8_t*, size_t);
};

/* Limelight provides the context only at init and joins decoder threads before cleanup. */
static struct xscc_moonlight_audio_sink active_audio;

static int configure_audio(int audio_configuration, const POPUS_MULTISTREAM_CONFIGURATION opus,
                           void* context, int flags) {
    (void) audio_configuration;
    (void) flags;
    const struct xscc_moonlight_audio_sink* sink = context;
    if (sink == NULL || opus->sampleRate <= 0 || opus->samplesPerFrame <= 0
        || opus->channelCount <= 0 || opus->channelCount > AUDIO_CONFIGURATION_MAX_CHANNEL_COUNT
        || opus->streams <= 0 || opus->streams > AUDIO_CONFIGURATION_MAX_CHANNEL_COUNT
        || opus->coupledStreams < 0 || opus->coupledStreams > opus->streams) {
        return -1;
    }
    struct xscc_moonlight_opus_format format = {
        .sample_rate = (uint32_t) opus->sampleRate,
        .samples_per_frame = (uint32_t) opus->samplesPerFrame,
        .channels = (uint8_t) opus->channelCount,
        .streams = (uint8_t) opus->streams,
        .coupled_streams = (uint8_t) opus->coupledStreams,
    };
    _Static_assert(sizeof(format.mapping) == sizeof(opus->mapping), "Opus channel mapping size");
    memcpy(format.mapping, opus->mapping, format.channels);
    active_audio = *sink;
    active_audio.configure(active_audio.context, &format);
    return 0;
}

static void queue_audio(char* packet, int length) {
    if (length >= 0) {
        active_audio.packet(active_audio.context, (const uint8_t*) packet, (size_t) length);
    }
}

static void cleanup_audio(void) {
    active_audio = (struct xscc_moonlight_audio_sink) {0};
}

int xscc_moonlight_start(const struct xscc_moonlight_launch* launch,
                         const struct xscc_moonlight_audio_sink* audio_sink) {
    SERVER_INFORMATION server;
    STREAM_CONFIGURATION stream;
    DECODER_RENDERER_CALLBACKS video;
    AUDIO_RENDERER_CALLBACKS audio;
    LiInitializeServerInformation(&server);
    LiInitializeStreamConfiguration(&stream);
    LiInitializeVideoCallbacks(&video);
    LiInitializeAudioCallbacks(&audio);

    server.address = launch->host;
    server.serverInfoAppVersion = launch->app_version;
    server.serverInfoGfeVersion = launch->gfe_version;
    server.rtspSessionUrl = launch->rtsp_url;
    server.serverCodecModeSupport = launch->codec_modes;

    stream.width = launch->width;
    stream.height = launch->height;
    stream.fps = launch->fps;
    stream.bitrate = launch->bitrate_kbps;
    stream.packetSize = 1024; /* Recommended default in STREAM_CONFIGURATION. */
    stream.streamingRemotely = STREAM_CFG_AUTO;
    stream.audioConfiguration = AUDIO_CONFIGURATION_STEREO;
    stream.supportedVideoFormats = VIDEO_FORMAT_H264;
    stream.encryptionFlags = ENCFLG_ALL;
    _Static_assert(sizeof(stream.remoteInputAesKey) == sizeof(launch->input_key), "Input key size");
    _Static_assert(sizeof(stream.remoteInputAesIv) == sizeof(launch->input_iv), "Input IV size");
    memcpy(stream.remoteInputAesKey, launch->input_key, sizeof(stream.remoteInputAesKey));
    memcpy(stream.remoteInputAesIv, launch->input_iv, sizeof(stream.remoteInputAesIv));
    video.capabilities = CAPABILITY_PULL_RENDERER;
    audio.init = configure_audio;
    audio.decodeAndPlaySample = queue_audio;
    audio.cleanup = cleanup_audio;
    audio.capabilities = CAPABILITY_SUPPORTS_ARBITRARY_AUDIO_DURATION;

    return LiStartConnection(&server, &stream, NULL, &video, &audio, NULL, 0, (void*) audio_sink, 0);
}

int xscc_moonlight_poll_video(uint8_t* buffer, size_t capacity, size_t* length, bool* key_frame) {
    VIDEO_FRAME_HANDLE handle;
    PDECODE_UNIT unit;
    if (!LiPollNextVideoFrame(&handle, &unit)) {
        return 0;
    }

    if (unit->fullLength <= 0 || (size_t) unit->fullLength > capacity) {
        LiCompleteVideoFrame(handle, DR_NEED_IDR);
        return -1;
    }

    size_t copied = 0;
    for (PLENTRY entry = unit->bufferList; entry != NULL; entry = entry->next) {
        if (entry->length <= 0 || (size_t) entry->length > (size_t) unit->fullLength - copied) {
            LiCompleteVideoFrame(handle, DR_NEED_IDR);
            return -1;
        }
        memcpy(buffer + copied, entry->data, (size_t) entry->length);
        copied += (size_t) entry->length;
    }
    if (copied != (size_t) unit->fullLength) {
        LiCompleteVideoFrame(handle, DR_NEED_IDR);
        return -1;
    }

    *length = copied;
    *key_frame = unit->frameType == FRAME_TYPE_IDR;
    LiCompleteVideoFrame(handle, DR_OK);
    return 1;
}

int xscc_moonlight_pointer_button(uint8_t button, bool pressed) {
    int moonlight_button;
    switch (button) {
        case 0: moonlight_button = BUTTON_LEFT; break;
        case 1: moonlight_button = BUTTON_MIDDLE; break;
        case 2: moonlight_button = BUTTON_RIGHT; break;
        case 3: moonlight_button = BUTTON_X1; break;
        case 4: moonlight_button = BUTTON_X2; break;
        default: return LI_ERR_UNSUPPORTED;
    }
    return LiSendMouseButtonEvent(pressed ? BUTTON_ACTION_PRESS : BUTTON_ACTION_RELEASE, moonlight_button);
}

int xscc_moonlight_key(uint8_t virtual_key, bool pressed, bool shift, bool control,
                       bool alt, bool meta, bool extended) {
    char modifiers = (shift ? MODIFIER_SHIFT : 0) | (control ? MODIFIER_CTRL : 0)
        | (alt ? MODIFIER_ALT : 0) | (meta ? MODIFIER_META : 0) | (extended ? MODIFIER_EXTENDED : 0);
    return LiSendKeyboardEvent(virtual_key, pressed ? KEY_ACTION_DOWN : KEY_ACTION_UP, modifiers);
}
