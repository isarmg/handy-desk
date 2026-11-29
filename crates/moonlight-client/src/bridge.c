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

int xscc_moonlight_start(const struct xscc_moonlight_launch* launch) {
    SERVER_INFORMATION server;
    STREAM_CONFIGURATION stream;
    DECODER_RENDERER_CALLBACKS video;
    LiInitializeServerInformation(&server);
    LiInitializeStreamConfiguration(&stream);
    LiInitializeVideoCallbacks(&video);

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

    return LiStartConnection(&server, &stream, NULL, &video, NULL, NULL, 0, NULL, 0);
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
