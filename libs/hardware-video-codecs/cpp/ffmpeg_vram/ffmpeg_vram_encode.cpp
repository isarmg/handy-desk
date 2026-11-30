extern "C" {
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/imgutils.h>
#include <libavutil/log.h>
#include <libavutil/opt.h>
#include <libavutil/time.h>
}

#ifdef _WIN32
#include <libavutil/hwcontext_d3d11va.h>
#endif

#include <initializer_list>
#include <memory>
#include <utility>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "callback.h"
#include "common.h"
#include "system.h"
#include "amf_keyframe_request.h"
#include "amf_input_queue.h"
#include "amf_worker.h"
#include "gpu_retirement.h"

#define LOG_MODULE "FFMPEG_VRAM_ENC"
#include <log.h>
#include <util.h>

namespace {

void lockContext(void *lock_ctx);
void unlockContext(void *lock_ctx);

enum class EncoderDriver {
  NVENC,
  AMF,
  QSV,
};

class Encoder {
public:
  Encoder(EncoderDriver driver, const char *name, AVHWDeviceType device_type,
          AVHWDeviceType derived_device_type, AVPixelFormat hw_pixfmt,
          AVPixelFormat sw_pixfmt) {
    driver_ = driver;
    name_ = name;
    device_type_ = device_type;
    derived_device_type_ = derived_device_type;
    hw_pixfmt_ = hw_pixfmt;
    sw_pixfmt_ = sw_pixfmt;
  };
  EncoderDriver driver_;
  std::string name_;
  AVHWDeviceType device_type_;
  AVHWDeviceType derived_device_type_;
  AVPixelFormat hw_pixfmt_;
  AVPixelFormat sw_pixfmt_;
};

class FFmpegVRamEncoder {
public:
  AVCodecContext *c_ = NULL;
  AVBufferRef *hw_device_ctx_ = NULL;
  AVFrame *frame_ = NULL;
  AVFrame *mapped_frame_ = NULL;
  ID3D11Texture2D *encode_texture_ = NULL; // no free
  AVPacket *pkt_ = NULL;
  std::unique_ptr<NativeDevice> native_ = nullptr;
  ID3D11Device *d3d11Device_ = NULL;
  ID3D11DeviceContext *d3d11DeviceContext_ = NULL;
  std::unique_ptr<Encoder> encoder_ = nullptr;

  void *handle_ = nullptr;
  int64_t luid_;
  DataFormat dataFormat_;
  int32_t width_ = 0;
  int32_t height_ = 0;
  int32_t kbs_;
  int32_t framerate_;
  int32_t gop_;
  bool amf_pipeline_ = false;
  AmfKeyframeRequest keyframe_request_;
  std::atomic<bool> retiring_{false};
  bool retired_ = false;
  bool drain_sent_ = false;
  ComPtr<ID3D11Query> retirement_capture_event_, retirement_encode_event_,
      retirement_extra_capture_event_;
  ComPtr<ID3D11DeviceContext> retirement_extra_capture_context_;
  unsigned int pending_frames_ = 0;
  std::chrono::steady_clock::time_point amf_progress_at_{};
#ifdef STREAM_DEBUG
  std::chrono::steady_clock::time_point amf_next_slow_log_{};
  int64_t amf_logged_slow_ms_ = 0;
  std::mutex amf_slow_log_lock_;
#endif
  std::atomic<int> amf_error_{0};
  std::unique_ptr<NativeDevice> amf_device_;
  struct CaptureSlot {
    ComPtr<ID3D11Texture2D> capture, encoder;
    ComPtr<IDXGIKeyedMutex> capture_mutex, encoder_mutex;
    NativeDevice::BgraToNv12Views conversion_views;
    std::chrono::steady_clock::time_point submitted{};
  };
  std::array<CaptureSlot, AmfInputQueue::capacity> amf_inputs_;
  AmfInputQueue amf_input_queue_;
  std::unique_ptr<AmfWorker> amf_worker_;
  int64_t amf_last_submitted_pts_ = -1;
  struct PreparedInput { int64_t pts; bool replay; };
  PreparedInput amf_prepared_{};
  bool amf_input_prepared_ = false;
  std::chrono::steady_clock::time_point amf_prepared_at_{};

  const int align_ = 0;
  const bool full_range_ = false;
  const bool bt709_ = false;
  FFmpegVRamEncoder(void *handle, int64_t luid, DataFormat dataFormat,
                    int32_t width, int32_t height, int32_t kbs,
                    int32_t framerate, int32_t gop) {
    handle_ = handle;
    luid_ = luid;
    dataFormat_ = dataFormat;
    width_ = width;
    height_ = height;
    kbs_ = kbs;
    framerate_ = framerate;
    gop_ = gop;
  }

  ~FFmpegVRamEncoder() {}

  bool init() {
    const AVCodec *codec = NULL;
    int ret;

    native_ = std::make_unique<NativeDevice>();
    if (!native_->Init(luid_, (ID3D11Device *)handle_)) {
      LOG_ERROR(std::string("NativeDevice init failed"));
      return false;
    }
    d3d11Device_ = native_->device_.Get();
    d3d11Device_->AddRef();
    d3d11DeviceContext_ = native_->context_.Get();
    d3d11DeviceContext_->AddRef();

    AdapterVendor vendor = native_->GetVendor();
    if (!choose_encoder(vendor)) {
      return false;
    }
          LOG_INFO(std::string("encoder name: ") + encoder_->name_);
    if (!(codec = avcodec_find_encoder_by_name(encoder_->name_.c_str()))) {
      LOG_ERROR(std::string("Codec ") + encoder_->name_ + " not found");
      return false;
    }

    if (!(c_ = avcodec_alloc_context3(codec))) {
      LOG_ERROR(std::string("Could not allocate video codec context"));
      return false;
    }

    /* resolution must be a multiple of two */
    c_->width = width_;
    c_->height = height_;
    c_->pix_fmt = encoder_->hw_pixfmt_;
    c_->sw_pix_fmt = encoder_->sw_pixfmt_;
    util_encode::set_av_codec_ctx(c_, encoder_->name_, kbs_, gop_, framerate_);
    if (!util_encode::set_lantency_free(c_->priv_data, encoder_->name_)) {
      return false;
    }
    amf_pipeline_ = encoder_->driver_ == EncoderDriver::AMF;
    if (amf_pipeline_) {
      // Keep AMF's asynchronous D3D work off DesktopDup's immediate context.
      amf_device_ = std::make_unique<NativeDevice>();
      if (!amf_device_->Init(luid_, nullptr))
        return false;
      d3d11Device_->Release();
      d3d11DeviceContext_->Release();
      d3d11Device_ = amf_device_->device_.Get();
      d3d11Device_->AddRef();
      d3d11DeviceContext_ = amf_device_->context_.Get();
      d3d11DeviceContext_->AddRef();
      if ((ret = av_opt_set_int(c_->priv_data, "query_timeout", 0, 0)) < 0)
        return false;
    }
    // util_encode::set_quality(c_->priv_data, encoder_->name_, Quality_Default);
    util_encode::set_rate_control(c_, encoder_->name_, RC_CBR, -1);
    if (amf_pipeline_) {
      c_->rc_max_rate = c_->bit_rate;
      if (av_opt_set(c_->priv_data, "rc", "vbr_peak", 0) < 0)
        return false;
      if (dataFormat_ == H265 && framerate_ > 60 && c_->bit_rate > 0) {
        // Limit IDR bursts to four frame budgets at the initial encode rate.
        const int64_t max_au_bits = c_->bit_rate * 4 / framerate_;
        if (av_opt_set_int(c_->priv_data, "max_au_size", max_au_bits, 0) < 0)
          return false;
      }
    }
    util_encode::set_others(c_->priv_data, encoder_->name_);

    hw_device_ctx_ = av_hwdevice_ctx_alloc(encoder_->device_type_);
    if (!hw_device_ctx_) {
      LOG_ERROR(std::string("av_hwdevice_ctx_create failed"));
      return false;
    }

    AVHWDeviceContext *deviceContext =
        (AVHWDeviceContext *)hw_device_ctx_->data;
    AVD3D11VADeviceContext *d3d11vaDeviceContext =
        (AVD3D11VADeviceContext *)deviceContext->hwctx;
    d3d11vaDeviceContext->device = d3d11Device_;
    d3d11vaDeviceContext->device_context = d3d11DeviceContext_;
    d3d11vaDeviceContext->lock = lockContext;
    d3d11vaDeviceContext->unlock = unlockContext;
    d3d11vaDeviceContext->lock_ctx = this;
    ret = av_hwdevice_ctx_init(hw_device_ctx_);
    if (ret < 0) {
      LOG_ERROR(std::string("av_hwdevice_ctx_init failed, ret = ") + av_err2str(ret));
      return false;
    }
    if (encoder_->derived_device_type_ != AV_HWDEVICE_TYPE_NONE) {
      AVBufferRef *derived_context = nullptr;
      ret = av_hwdevice_ctx_create_derived(
          &derived_context, encoder_->derived_device_type_, hw_device_ctx_, 0);
      if (ret) {
            LOG_ERROR(std::string("av_hwdevice_ctx_create_derived failed, err = ") +
              av_err2str(ret));
        return false;
      }
      av_buffer_unref(&hw_device_ctx_);
      hw_device_ctx_ = derived_context;
    }
    c_->hw_device_ctx = av_buffer_ref(hw_device_ctx_);
    if (!set_hwframe_ctx()) {
      return false;
    }

    if (!(pkt_ = av_packet_alloc())) {
      LOG_ERROR(std::string("Could not allocate video packet"));
      return false;
    }

    if ((ret = avcodec_open2(c_, codec, NULL)) < 0) {
      LOG_ERROR(std::string("avcodec_open2 failed, ret = ") + av_err2str(ret) +
                ", name: " + encoder_->name_);
      return false;
    }

    if (!(frame_ = av_frame_alloc())) {
      LOG_ERROR(std::string("Could not allocate video frame"));
      return false;
    }
    frame_->format = c_->pix_fmt;
    frame_->width = c_->width;
    frame_->height = c_->height;
    frame_->color_range = c_->color_range;
    frame_->color_primaries = c_->color_primaries;
    frame_->color_trc = c_->color_trc;
    frame_->colorspace = c_->colorspace;
    frame_->chroma_location = c_->chroma_sample_location;

    if ((ret = av_hwframe_get_buffer(c_->hw_frames_ctx, frame_, 0)) < 0) {
      LOG_ERROR(std::string("av_frame_get_buffer failed, ret = ") + av_err2str(ret));
      return false;
    }
    if (frame_->format == AV_PIX_FMT_QSV) {
      mapped_frame_ = av_frame_alloc();
      if (!mapped_frame_) {
        LOG_ERROR(std::string("Could not allocate mapped video frame"));
        return false;
      }
      mapped_frame_->format = AV_PIX_FMT_D3D11;
      ret = av_hwframe_map(mapped_frame_, frame_,
                           AV_HWFRAME_MAP_WRITE | AV_HWFRAME_MAP_OVERWRITE);
      if (ret) {
        LOG_ERROR(std::string("av_hwframe_map failed, err = ") + av_err2str(ret));
        return false;
      }
      encode_texture_ = (ID3D11Texture2D *)mapped_frame_->data[0];
    } else {
      encode_texture_ = (ID3D11Texture2D *)frame_->data[0];
    }

    if (amf_pipeline_ && amf_high_rate_hevc(framerate_, dataFormat_ == H265)) {
      amf_worker_ = std::make_unique<AmfWorker>();
      try {
        if (!amf_worker_->start([this] { run_amf_worker(); }))
          amf_worker_.reset();
      } catch (const std::system_error &) {
        amf_worker_.reset();
      }
    }
    return true;
  }

  int encode(void *texture, EncodeCallback callback, void *obj, int64_t ms) {
    if (retiring_)
      return AVERROR(EPIPE);
    if (amf_pipeline_) {
      if (amf_error_ < 0) return amf_error_;
      int ret = queue_amf_capture(static_cast<ID3D11Texture2D *>(texture), ms);
      // A full input queue still has output to drain. The new texture was never encoded.
      if (ret >= 0 || ret == AVERROR(EAGAIN)) return poll(callback, obj);
      if (ret < 0) amf_error_ = ret;
      return ret;
    }

    if (!convert(texture))
      return -1;

    return do_encode(callback, obj, ms);
  }

  int poll(EncodeCallback callback, void *obj) {
    if (!amf_pipeline_) return 0;
    if (amf_worker_) {
      amf_worker_->collect_packets(callback, obj);
      return amf_error_.load();
    }
    const int ret = pump_amf(callback, obj);
    if (ret < 0) amf_error_ = ret;
    return ret;
  }

  int input_ready() {
    if (retiring_) return AVERROR(EPIPE);
    if (!amf_pipeline_) return 1;
    if (amf_error_ < 0) return amf_error_;
    // A queued slot stays owned until conversion releases it. At high refresh
    // check FIFO space here and acquire a keyed slot only for the actual copy.
    if (framerate_ > 60) {
      const auto lock = lock_amf_inputs();
      return amf_input_queue_.reservable_capture() >= 0 ? 1 : 0;
    }
    int failure = 0;
    const auto slot = amf_input_queue_.available([&](std::size_t index) {
      auto &input = amf_inputs_[index];
      if (failure) return false;
      if (!input.capture_mutex) return true;
      const int acquired = acquire_amf_capture(input);
      if (acquired <= 0) {
        failure = acquired;
        return false;
      }
      if (input.capture_mutex->ReleaseSync(0) != S_OK)
        failure = AVERROR_EXTERNAL;
      return failure == 0;
    });
    return failure ? failure : (slot >= 0 ? 1 : 0);
  }

  int request_keyframe() {
    if (!amf_pipeline_ || retiring_) return 0;
    if (amf_worker_) {
      amf_worker_->keyframe.store(true);
      amf_worker_->notify();
      return 1;
    }
    return keyframe_request_.request(true) ? 1 : 0;
  }

  int replay_keyframe(EncodeCallback callback, void *obj, int64_t ms) {
    if (!amf_pipeline_) return 0;
    if (amf_worker_) {
      amf_worker_->replay_pts.store(ms);
      amf_worker_->notify();
      return poll(callback, obj);
    }
    const int ret = process_amf_replay(callback, obj, ms);
    if (ret < 0) amf_error_ = ret;
    return ret;
  }

  int retire(void *capture_device, int timeout_ms) {
    retiring_ = true; // Owner stops submissions before asking the codec to drain.
    if (retired_)
      return 0;
    auto deadline = gpu_retirement_deadline(timeout_ms);
    if (amf_worker_ && !amf_worker_->stop(deadline))
      return retirement_error("encoder_worker", AVERROR(ETIMEDOUT));
    int ret = drain_encoder_for_retirement(c_, pkt_, drain_sent_, deadline);
    if (ret < 0)
      return retirement_error("codec_drain", ret);
    pending_frames_ = 0;
    ret = wait_context_for_retirement(native_->device_.Get(), native_->context_.Get(),
                                      retirement_capture_event_, deadline);
    if (ret < 0)
      return retirement_error("capture_context", ret);
    if (amf_device_) {
      ret = wait_context_for_retirement(amf_device_->device_.Get(), amf_device_->context_.Get(),
                                        retirement_encode_event_, deadline);
      if (ret < 0)
        return retirement_error("encode_context", ret);
    }
    if (capture_device && capture_device != native_->device_.Get()) {
      ret = wait_capture_for_retirement(static_cast<ID3D11Device *>(capture_device),
                                        retirement_extra_capture_context_,
                                        retirement_extra_capture_event_, deadline);
      if (ret < 0)
        return retirement_error("desktop_duplication_context", ret);
    }
    retired_ = true;
    return 0;
  }

  void destroy() {
    if (amf_worker_) {
      amf_worker_->join();
      amf_worker_.reset();
    }
    if (pkt_)
      av_packet_free(&pkt_);
    if (frame_)
      av_frame_free(&frame_);
    if (mapped_frame_)
      av_frame_free(&mapped_frame_);
    if (c_)
      avcodec_free_context(&c_);
    if (hw_device_ctx_) {
      av_buffer_unref(&hw_device_ctx_);
      // AVHWDeviceContext takes ownership of d3d11 object
      d3d11Device_ = nullptr;
      d3d11DeviceContext_ = nullptr;
    } else {
      SAFE_RELEASE(d3d11Device_);
      SAFE_RELEASE(d3d11DeviceContext_);
    }
  }

  int set_bitrate(int kbs) {
    std::unique_lock<std::mutex> lock;
    if (amf_worker_)
      lock = std::unique_lock<std::mutex>(amf_worker_->codec_control);
    const bool changed = util_encode::change_bit_rate(c_, encoder_->name_, kbs);
    if (changed && amf_pipeline_)
      c_->rc_max_rate = c_->bit_rate;
    return changed ? 0 : -1;
  }

  int set_framerate(int framerate) {
    // Native FPS is negotiated at codec open. Input PTS stays in milliseconds.
    return framerate == framerate_ ? 0 : AVERROR(ENOSYS);
  }

private:
  std::unique_lock<std::mutex> lock_amf_inputs() {
    if (amf_worker_) return std::unique_lock<std::mutex>(amf_worker_->mailbox);
    return {};
  }

  void run_amf_worker() noexcept {
    try {
      while (!amf_worker_->stopping() && !retiring_ && amf_error_ >= 0) {
        int result;
        {
          std::lock_guard<std::mutex> lock(amf_worker_->codec_control);
          if (amf_worker_->keyframe.exchange(false))
            keyframe_request_.request(true);
          result = pump_amf(nullptr, nullptr);
          const int64_t pts = amf_worker_->replay_pts.exchange(-1);
          if (result >= 0 && pts >= 0)
            result = process_amf_replay(nullptr, nullptr, pts);
        }
        if (retiring_ || amf_worker_->stopping()) return;
        if (result < 0) {
          amf_error_ = result;
          return;
        }
        bool pending = pending_frames_ > 0 || amf_input_prepared_;
        {
          const auto lock = lock_amf_inputs();
          pending = pending || amf_input_queue_.front() != nullptr;
        }
        if (!amf_worker_->wait(pending && amf_worker_->packet_space())) {
          amf_error_ = AVERROR_EXTERNAL;
          return;
        }
      }
    } catch (...) {
      amf_error_ = AVERROR_EXTERNAL;
    }
  }

  int process_amf_replay(EncodeCallback callback, void *obj, int64_t ms) {
    if (!keyframe_request_.pending()) return 0;
    int ret = pump_amf(callback, obj);
    if (ret < 0 || !keyframe_request_.pending() || amf_input_prepared_
        || pending_frames_ >= amf_pending_frame_limit(framerate_, dataFormat_ == H265)
        || (amf_worker_ && ms <= amf_last_submitted_pts_))
      return ret;
    int latest;
    {
      const auto lock = lock_amf_inputs();
      latest = amf_input_queue_.begin_replay();
    }
    if (latest < 0) return 0;
    ret = prepare_amf_input(latest, 0);
    {
      const auto lock = lock_amf_inputs();
      amf_input_queue_.end_replay();
    }
    if (ret <= 0) return ret;
    amf_prepared_ = PreparedInput{ms, true};
    amf_input_prepared_ = true;
    amf_prepared_at_ = util::now();
    return pump_amf(callback, obj);
  }

  int retirement_error(const char *phase, int error) const {
    LOG_ERROR(std::string("video_gpu_retirement phase=") + phase +
              " encoder=" + encoder_->name_ + " code=" + std::to_string(error));
    return error;
  }

#ifdef STREAM_DEBUG
  void log_slow_amf(
      const char *phase, std::chrono::steady_clock::time_point started,
      std::initializer_list<std::pair<const char *, std::chrono::steady_clock::duration>> stages = {}) {
    const auto now = util::now();
    const auto elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(now - started);
    if (elapsed.count() < 16) return;
    {
      std::lock_guard<std::mutex> lock(amf_slow_log_lock_);
      if (now >= amf_next_slow_log_) {
        amf_next_slow_log_ = now + std::chrono::seconds(1);
        amf_logged_slow_ms_ = 0;
      }
      if (elapsed.count() < amf_logged_slow_ms_ * 2) return;
      amf_logged_slow_ms_ = elapsed.count();
    }
    auto message = std::string("host_amf_slow phase=") + phase +
                   " elapsed_ms=" + std::to_string(elapsed.count());
    for (const auto &stage : stages) {
      message += ' ';
      message += stage.first;
      message += '=';
      message += std::to_string(std::chrono::duration<double, std::milli>(stage.second).count());
    }
    LOG_WARN(message);
  }
#endif

  static int acquire_amf_capture(CaptureSlot &slot) {
    const HRESULT hr = slot.capture_mutex->AcquireSync(0, 0);
    if (hr == static_cast<HRESULT>(WAIT_TIMEOUT))
      return util::elapsed_ms(slot.submitted) >= ENCODE_TIMEOUT_MS ? AVERROR(ETIMEDOUT) : 0;
    return hr == S_OK ? 1 : AVERROR_EXTERNAL;
  }

  int queue_amf_capture(ID3D11Texture2D *input, int64_t pts) {
    if (!input) return AVERROR(EINVAL);
    D3D11_TEXTURE2D_DESC desc{};
    input->GetDesc(&desc);
    if (desc.MipLevels != 1 || desc.ArraySize != 1 || desc.SampleDesc.Count != 1)
      return AVERROR(EINVAL);
    if (amf_worker_) return queue_worker_capture(input, desc, pts);
    int failure = 0;
    const auto index = amf_input_queue_.available([&](std::size_t i) {
      if (failure) return false;
      auto &input_slot = amf_inputs_[i];
      if (!input_slot.capture_mutex) return true;
      const int acquired = acquire_amf_capture(input_slot);
      if (acquired < 0) failure = acquired;
      return acquired > 0;
    });
    if (failure) return failure;
    if (index < 0) return AVERROR(EAGAIN);
    const auto copied = write_amf_capture(amf_inputs_[index], input, desc);
    if (copied < 0) return copied;
    return amf_input_queue_.publish(index, pts) ? 0 : AVERROR_BUG;
  }

  int queue_worker_capture(ID3D11Texture2D *input, D3D11_TEXTURE2D_DESC desc, int64_t pts) {
    int index;
    {
      const auto lock = lock_amf_inputs();
      index = amf_input_queue_.reserve_capture();
    }
    if (index < 0) return AVERROR(EAGAIN);

    int copied;
    try {
      auto &slot = amf_inputs_[index];
      const int acquired = slot.capture_mutex ? acquire_amf_capture(slot) : 1;
      copied = acquired > 0 ? write_amf_capture(slot, input, desc)
                           : acquired < 0 ? acquired : AVERROR(EAGAIN);
    } catch (...) {
      const auto lock = lock_amf_inputs();
      amf_input_queue_.release_capture();
      throw;
    }
    {
      const auto lock = lock_amf_inputs();
      const auto slot = amf_input_queue_.release_capture();
      if (copied >= 0 && !amf_input_queue_.publish(slot, pts))
        copied = AVERROR_BUG;
    }
    if (copied >= 0) amf_worker_->notify();
    return copied;
  }

  int write_amf_capture(CaptureSlot &slot, ID3D11Texture2D *input, D3D11_TEXTURE2D_DESC desc) {
#ifdef STREAM_DEBUG
    const auto started = util::now();
#endif
    if (!slot.capture) {
      desc.Usage = D3D11_USAGE_DEFAULT;
      desc.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
      desc.CPUAccessFlags = 0;
      desc.MiscFlags = D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX;
      CaptureSlot created;
      if (FAILED(native_->device_->CreateTexture2D(&desc, nullptr, &created.capture)))
        return AVERROR_EXTERNAL;
      ComPtr<IDXGIResource> resource;
      HANDLE shared = nullptr;
      if (FAILED(created.capture.As(&resource)) || FAILED(resource->GetSharedHandle(&shared))
          || FAILED(amf_device_->device_->OpenSharedResource(shared, IID_PPV_ARGS(&created.encoder)))
          || FAILED(created.capture.As(&created.capture_mutex))
          || FAILED(created.encoder.As(&created.encoder_mutex))) return AVERROR_EXTERNAL;
      if (created.capture_mutex->AcquireSync(0, 0) != S_OK) return AVERROR_EXTERNAL;
      slot = std::move(created);
    }
    D3D11_TEXTURE2D_DESC owned{};
    slot.capture->GetDesc(&owned);
    if (owned.Width != desc.Width || owned.Height != desc.Height || owned.Format != desc.Format) {
      return slot.capture_mutex->ReleaseSync(0) == S_OK ? AVERROR(EINVAL) : AVERROR_EXTERNAL;
    }
    native_->context_->CopyResource(slot.capture.Get(), input);
    // ReleaseSync submits the writes to the keyed surface. A separate full
    // context flush here stalled the capture thread under AMD driver load.
    if (framerate_ <= 60) native_->context_->Flush();
#ifdef STREAM_DEBUG
    const auto releasing = util::now();
#endif
    if (slot.capture_mutex->ReleaseSync(1) != S_OK) return AVERROR_EXTERNAL;
    slot.submitted = util::now();
#ifdef STREAM_DEBUG
    log_slow_amf("keyed_release", releasing);
    log_slow_amf("capture_copy", started);
#endif
    return 0;
  }

  int prepare_amf_input(std::size_t index, UINT64 key) {
#ifdef STREAM_DEBUG
    const auto started = util::now();
#endif
    auto &slot = amf_inputs_[index];
    const HRESULT locked = slot.encoder_mutex->AcquireSync(key, 0);
    if (locked == static_cast<HRESULT>(WAIT_TIMEOUT))
      return util::elapsed_ms(slot.submitted) >= ENCODE_TIMEOUT_MS ? AVERROR(ETIMEDOUT) : 0;
    if (locked != S_OK) return AVERROR_EXTERNAL;
#ifdef STREAM_DEBUG
    const auto acquired = util::now();
#endif
    int ret = 0;
    if (!av_frame_is_writable(frame_)) {
      av_frame_unref(frame_);
      frame_->format = c_->pix_fmt;
      frame_->width = c_->width;
      frame_->height = c_->height;
      frame_->color_range = c_->color_range;
      frame_->color_primaries = c_->color_primaries;
      frame_->color_trc = c_->color_trc;
      frame_->colorspace = c_->colorspace;
      frame_->chroma_location = c_->chroma_sample_location;
      ret = av_hwframe_get_buffer(c_->hw_frames_ctx, frame_, 0);
      if (ret >= 0) encode_texture_ = reinterpret_cast<ID3D11Texture2D *>(frame_->data[0]);
    }
#ifdef STREAM_DEBUG
    const auto converting = util::now();
#endif
    if (ret >= 0) {
      const auto color_in = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
      const auto color_out = bt709_
          ? (full_range_ ? DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709 : DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709)
          : (full_range_ ? DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601 : DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601);
      const bool high_refresh = framerate_ > 60;
      if (!amf_device_->BgraToNv12(slot.encoder.Get(), encode_texture_, width_, height_,
                                  color_in, color_out, high_refresh ? framerate_ : 30,
                                  high_refresh ? &slot.conversion_views : nullptr))
        ret = AVERROR_EXTERNAL;
    }
#ifdef STREAM_DEBUG
    const auto flushing = util::now();
#endif
    // The keyed release synchronizes the shared BGRA read. The NV12 output
    // of that blit stays on the same D3D11 device as AMF.
    if (!amf_high_rate_hevc(framerate_, dataFormat_ == H265))
      amf_device_->context_->Flush();
    slot.submitted = util::now();
    const HRESULT released = slot.encoder_mutex->ReleaseSync(0);
    if (released != S_OK) return AVERROR_EXTERNAL;
#ifdef STREAM_DEBUG
    log_slow_amf("convert", started,
                 {{"acquire_ms", acquired - started},
                  {"buffer_ms", converting - acquired},
                  {"blt_ms", flushing - converting},
                  {"flush_ms", slot.submitted - flushing},
                  {"release_ms", util::now() - slot.submitted}});
#endif
    return ret < 0 ? ret : 1;
  }

  int pump_amf(EncodeCallback callback, const void *obj) {
    if (retiring_) return AVERROR(EPIPE);
    if (amf_error_ < 0) return amf_error_;
    int ret = receive_pending(callback, obj);
    if (ret < 0) return ret;
    // At 240 fps an AMF HEVC frame can still be running two capture periods
    // later. Bound codec work separately from the two captured BGRA slots.
    const auto pending_limit = amf_pending_frame_limit(framerate_, dataFormat_ == H265);
    while (pending_frames_ < pending_limit) {
      if (!amf_input_prepared_) {
        AmfInputQueue::Frame input{};
        {
          const auto lock = lock_amf_inputs();
          const auto queued = amf_input_queue_.front();
          if (!queued) break;
          input = *queued;
        }
        ret = prepare_amf_input(input.slot, 1);
        if (ret <= 0) return ret;
        amf_prepared_ = PreparedInput{input.pts, false};
        amf_input_prepared_ = true;
        amf_prepared_at_ = util::now();
      }
      frame_->pts = amf_prepared_.pts;
      frame_->pict_type = keyframe_request_.pending() ? AV_PICTURE_TYPE_I : AV_PICTURE_TYPE_NONE;
#ifdef STREAM_DEBUG
      const auto started = util::now();
#endif
      ret = avcodec_send_frame(c_, frame_);
      frame_->pict_type = AV_PICTURE_TYPE_NONE;
      keyframe_request_.submitted(ret);
#ifdef STREAM_DEBUG
      log_slow_amf("send_frame", started);
#endif
      if (ret == AVERROR(EAGAIN))
        return util::elapsed_ms(amf_prepared_at_) >= ENCODE_TIMEOUT_MS ? AVERROR(ETIMEDOUT) : 0;
      if (ret < 0) return ret;
      if (!amf_prepared_.replay) {
        const auto lock = lock_amf_inputs();
        amf_input_queue_.consumed();
      }
      if (amf_worker_) amf_last_submitted_pts_ = amf_prepared_.pts;
      amf_input_prepared_ = false;
      if (pending_frames_++ == 0) amf_progress_at_ = util::now();
      ret = receive_pending(callback, obj);
      if (ret < 0) return ret;
    }
    return 0;
  }

  bool choose_encoder(AdapterVendor vendor) {
    if (ADAPTER_VENDOR_NVIDIA == vendor) {
      const char *name = nullptr;
      if (dataFormat_ == H264) {
        name = "h264_nvenc";
      } else if (dataFormat_ == H265) {
        name = "hevc_nvenc";
      } else {
        LOG_ERROR(std::string("Unsupported data format: ") + std::to_string(dataFormat_));
        return false;
      }
      encoder_ = std::make_unique<Encoder>(
          EncoderDriver::NVENC, name, AV_HWDEVICE_TYPE_D3D11VA,
          AV_HWDEVICE_TYPE_NONE, AV_PIX_FMT_D3D11, AV_PIX_FMT_NV12);
      return true;
    } else if (ADAPTER_VENDOR_AMD == vendor) {
      const char *name = nullptr;
      if (dataFormat_ == H264) {
        name = "h264_amf";
      } else if (dataFormat_ == H265) {
        name = "hevc_amf";
      } else {
        LOG_ERROR(std::string("Unsupported data format: ") + std::to_string(dataFormat_));
        return false;
      }
      encoder_ = std::make_unique<Encoder>(
          EncoderDriver::AMF, name, AV_HWDEVICE_TYPE_D3D11VA,
          AV_HWDEVICE_TYPE_NONE, AV_PIX_FMT_D3D11, AV_PIX_FMT_NV12);
      return true;
    } else if (ADAPTER_VENDOR_INTEL == vendor) {
      const char *name = nullptr;
      if (dataFormat_ == H264) {
        name = "h264_qsv";
      } else if (dataFormat_ == H265) {
        name = "hevc_qsv";
      } else {
        LOG_ERROR(std::string("Unsupported data format: ") + std::to_string(dataFormat_));
        return false;
      }
      encoder_ = std::make_unique<Encoder>(
          EncoderDriver::QSV, name, AV_HWDEVICE_TYPE_D3D11VA,
          AV_HWDEVICE_TYPE_QSV, AV_PIX_FMT_QSV, AV_PIX_FMT_NV12);
      return true;
    } else {
      LOG_ERROR(std::string("Unsupported vendor: ") + std::to_string(vendor));
      return false;
    }
    return false;
  }
  int receive_pending(EncodeCallback callback, const void *obj) {
    while (pending_frames_ > 0) {
      if (amf_worker_ && !amf_worker_->packet_space()) return 0;
#ifdef STREAM_DEBUG
      const auto started = util::now();
#endif
      const int ret = avcodec_receive_packet(c_, pkt_);
#ifdef STREAM_DEBUG
      log_slow_amf("receive_packet", started);
#endif
      if (ret == AVERROR(EAGAIN))
        return util::elapsed_ms(amf_progress_at_) >= ENCODE_TIMEOUT_MS ? AVERROR(ETIMEDOUT) : 0;
      if (ret < 0)
        return ret;
      --pending_frames_;
      amf_progress_at_ = util::now();
      if (!pkt_->data || pkt_->size <= 0) {
        av_packet_unref(pkt_);
        return AVERROR_INVALIDDATA;
      }
      if (amf_worker_) {
        if (!amf_worker_->publish_packet(pkt_)) {
          av_packet_unref(pkt_);
          return AVERROR(ENOMEM);
        }
      } else if (callback) {
        callback(pkt_->data, pkt_->size, pkt_->flags & AV_PKT_FLAG_KEY, obj, pkt_->pts);
      }
      av_packet_unref(pkt_);
    }
    return 0;
  }

  int do_encode(EncodeCallback callback, const void *obj, int64_t ms) {
    int ret;
    bool encoded = false;
    frame_->pts = ms;
    // FFmpeg copies the frame properties on a successful send. The pinned AMF
    // patch translates I into an actual IDR plus parameter-set headers.
    frame_->pict_type = keyframe_request_.pending() ? AV_PICTURE_TYPE_I : AV_PICTURE_TYPE_NONE;
    ret = avcodec_send_frame(c_, frame_);
    frame_->pict_type = AV_PICTURE_TYPE_NONE;
    keyframe_request_.submitted(ret);
    if (ret < 0) {
      LOG_ERROR(std::string("avcodec_send_frame failed, ret = ") + av_err2str(ret));
      return ret;
    }

    auto start = util::now();
    while (ret >= 0 && util::elapsed_ms(start) < ENCODE_TIMEOUT_MS) {
      if ((ret = avcodec_receive_packet(c_, pkt_)) < 0) {
        if (ret != AVERROR(EAGAIN)) {
          LOG_ERROR(std::string("avcodec_receive_packet failed, ret = ") + av_err2str(ret));
        }
        goto _exit;
      }
      if (!pkt_->data || !pkt_->size) {
        LOG_ERROR(std::string("avcodec_receive_packet failed, pkt size is 0"));
        goto _exit;
      }
      encoded = true;
      if (callback)
        callback(pkt_->data, pkt_->size, pkt_->flags & AV_PKT_FLAG_KEY, obj,
                 pkt_->pts);
    }
  _exit:
    av_packet_unref(pkt_);
    return encoded ? 0 : -1;
  }

  bool convert(void *texture) {
    if (frame_->format == AV_PIX_FMT_D3D11 ||
        frame_->format == AV_PIX_FMT_QSV) {
      ID3D11Texture2D *texture2D = (ID3D11Texture2D *)encode_texture_;
      D3D11_TEXTURE2D_DESC desc;
      texture2D->GetDesc(&desc);
      if (desc.Format != DXGI_FORMAT_NV12) {
        LOG_ERROR(std::string("convert: texture format mismatch, ") +
                  std::to_string(desc.Format) +
                  " != " + std::to_string(DXGI_FORMAT_NV12));
        return false;
      }
      DXGI_COLOR_SPACE_TYPE colorSpace_in =
          DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
      DXGI_COLOR_SPACE_TYPE colorSpace_out;
      if (bt709_) {
        if (full_range_) {
          colorSpace_out = DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709;
        } else {
          colorSpace_out = DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709;
        }
      } else {
        if (full_range_) {
          colorSpace_out = DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601;
        } else {
          colorSpace_out = DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601;
        }
      }
      const bool converted = native_->BgraToNv12((ID3D11Texture2D *)texture, texture2D,
                                                width_, height_, colorSpace_in, colorSpace_out);
      if (!converted) {
        LOG_ERROR(std::string("convert: BgraToNv12 failed"));
        return false;
      }
      return true;
    } else {
      LOG_ERROR(std::string("convert: unsupported format, ") +
                std::to_string(frame_->format));
      return false;
    }
  }

  bool set_hwframe_ctx() {
    AVBufferRef *hw_frames_ref;
    AVHWFramesContext *frames_ctx = NULL;
    int err = 0;
    bool ret = true;

    if (!(hw_frames_ref = av_hwframe_ctx_alloc(hw_device_ctx_))) {
      LOG_ERROR(std::string("av_hwframe_ctx_alloc failed."));
      return false;
    }
    frames_ctx = (AVHWFramesContext *)(hw_frames_ref->data);
    frames_ctx->format = encoder_->hw_pixfmt_;
    frames_ctx->sw_format = encoder_->sw_pixfmt_;
    frames_ctx->width = width_;
    frames_ctx->height = height_;
    frames_ctx->initial_pool_size = 0;
    if (encoder_->device_type_ == AV_HWDEVICE_TYPE_D3D11VA) {
      frames_ctx->initial_pool_size = amf_pipeline_ ? 0 : 1;
      AVD3D11VAFramesContext *frames_hwctx =
          (AVD3D11VAFramesContext *)frames_ctx->hwctx;
      frames_hwctx->BindFlags = D3D11_BIND_RENDER_TARGET;
      frames_hwctx->MiscFlags = 0;
    }
    if ((err = av_hwframe_ctx_init(hw_frames_ref)) < 0) {
      LOG_ERROR(std::string("av_hwframe_ctx_init failed."));
      av_buffer_unref(&hw_frames_ref);
      return false;
    }
    c_->hw_frames_ctx = av_buffer_ref(hw_frames_ref);
    if (!c_->hw_frames_ctx) {
      LOG_ERROR(std::string("av_buffer_ref failed"));
      ret = false;
    }
    av_buffer_unref(&hw_frames_ref);

    return ret;
  }
};

void lockContext(void *lock_ctx) { (void)lock_ctx; }

void unlockContext(void *lock_ctx) { (void)lock_ctx; }

} // namespace

extern "C" {
FFmpegVRamEncoder *ffmpeg_vram_new_encoder(void *handle, int64_t luid,
                                           DataFormat dataFormat, int32_t width,
                                           int32_t height, int32_t kbs,
                                           int32_t framerate, int32_t gop) {
  FFmpegVRamEncoder *encoder = NULL;
  try {
    encoder = new FFmpegVRamEncoder(handle, luid, dataFormat, width,
                                    height, kbs, framerate, gop);
    if (encoder) {
      if (encoder->init()) {
#ifdef STREAM_DEBUG
        if (encoder->amf_pipeline_) {
          const char *transfer = encoder->amf_worker_ ? "host_amf_transfer=keyed threaded=true"
                                                       : "host_amf_transfer=keyed threaded=false";
          LOG_INFO(transfer);
        }
#endif
        return encoder;
      }
    }
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("new FFmpegVRamEncoder failed, ") + std::string(e.what()));
  }
  if (encoder) {
    encoder->destroy();
    delete encoder;
    encoder = NULL;
  }
  return NULL;
}

int ffmpeg_vram_encode(FFmpegVRamEncoder *encoder, void *texture,
                       EncodeCallback callback, void *obj, int64_t ms) {
  try {
    return encoder->encode(texture, callback, obj, ms);
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("ffmpeg_vram_encode failed, ") + std::string(e.what()));
  }
  return -1;
}

void ffmpeg_vram_destroy_encoder(FFmpegVRamEncoder *encoder) {
  try {
    if (!encoder)
      return;
    encoder->destroy();
    delete encoder;
    encoder = NULL;
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("free encoder failed, ") + std::string(e.what()));
  }
}

int ffmpeg_vram_input_ready(FFmpegVRamEncoder *encoder) {
  if (!encoder) return AVERROR(EINVAL);
  try { return encoder->input_ready(); }
  catch (const std::exception &) { return AVERROR_EXTERNAL; }
}

int ffmpeg_vram_poll(FFmpegVRamEncoder *encoder, EncodeCallback callback, void *obj) {
  if (!encoder)
    return AVERROR(EINVAL);
  try {
    return encoder->poll(callback, obj);
  } catch (const std::exception &) {
    return AVERROR_EXTERNAL;
  }
}

int ffmpeg_vram_retire(FFmpegVRamEncoder *encoder, void *capture_device, int timeout_ms) {
  if (!encoder)
    return AVERROR(EINVAL);
  try {
    return encoder->retire(capture_device, timeout_ms);
  } catch (const std::exception &) {
    return AVERROR_EXTERNAL;
  }
}

int ffmpeg_vram_retire_capture(void *device, int timeout_ms) {
  ComPtr<ID3D11DeviceContext> context;
  ComPtr<ID3D11Query> event;
  return wait_capture_for_retirement(static_cast<ID3D11Device *>(device), context,
                                     event, gpu_retirement_deadline(timeout_ms));
}

int ffmpeg_vram_request_keyframe(FFmpegVRamEncoder *encoder) {
  if (!encoder)
    return AVERROR(EINVAL);
  return encoder->request_keyframe();
}

int ffmpeg_vram_replay_keyframe(FFmpegVRamEncoder *encoder, EncodeCallback callback,
                               void *obj, int64_t ms) {
  if (!encoder)
    return AVERROR(EINVAL);
  try {
    return encoder->replay_keyframe(callback, obj, ms);
  } catch (const std::exception &) {
    return AVERROR_EXTERNAL;
  }
}

int ffmpeg_vram_set_bitrate(FFmpegVRamEncoder *encoder, int kbs) {
  try {
    return encoder->set_bitrate(kbs);
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("ffmpeg_ram_set_bitrate failed, ") + std::string(e.what()));
  }
  return -1;
}

int ffmpeg_vram_set_framerate(FFmpegVRamEncoder *encoder, int32_t framerate) {
  try {
    return encoder->set_framerate(framerate);
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("ffmpeg_vram_set_framerate failed, ") + std::string(e.what()));
  }
  return -1;
}

int ffmpeg_vram_test_encode(int64_t *outLuids, int32_t *outVendors, int32_t maxDescNum,
                            int32_t *outDescNum, DataFormat dataFormat,
                            int32_t width, int32_t height, int32_t kbs,
                            int32_t framerate, int32_t gop,
                            const int64_t *excludedLuids, const int32_t *excludeFormats, int32_t excludeCount) {
  try {
    int count = 0;
    struct VendorMapping {
       AdapterVendor adapter_vendor;
       int driver_vendor;
    };
    VendorMapping vendors[] = {
      {ADAPTER_VENDOR_INTEL, VENDOR_INTEL},
      {ADAPTER_VENDOR_NVIDIA, VENDOR_NV},
      {ADAPTER_VENDOR_AMD, VENDOR_AMD}
    };
    
    for (auto vendorMap : vendors) {
      Adapters adapters;
      if (!adapters.Init(vendorMap.adapter_vendor))
        continue;
      for (auto &adapter : adapters.adapters_) {
        int64_t currentLuid = LUID(adapter.get()->desc1_);
        if (util::skip_test(excludedLuids, excludeFormats, excludeCount, currentLuid, dataFormat)) {
          continue;
        }
        
        FFmpegVRamEncoder *e = (FFmpegVRamEncoder *)ffmpeg_vram_new_encoder(
            (void *)adapter.get()->device_.Get(), currentLuid,
            dataFormat, width, height, kbs, framerate, gop);
        if (!e)
          continue;
        if (e->native_->EnsureTexture(e->width_, e->height_)) {
          e->native_->next();
          int32_t key_obj = 0;
          auto start = util::now();
          bool succ = ffmpeg_vram_encode(e, e->native_->GetCurrentTexture(), util_encode::vram_encode_test_callback,
                                 &key_obj, 0) == 0;
          while (succ && e->amf_pipeline_ && key_obj == 0 && util::elapsed_ms(start) < TEST_TIMEOUT_MS) {
            succ = e->poll(util_encode::vram_encode_test_callback, &key_obj) == 0;
            av_usleep(1000);
          }
          succ = succ && key_obj == 1;
          int64_t elapsed = util::elapsed_ms(start);
          if (succ && elapsed < TEST_TIMEOUT_MS) {
            outLuids[count] = currentLuid;
            outVendors[count] = (int32_t)vendorMap.driver_vendor;  // Map adapter vendor to driver vendor
            count += 1;
          }
        }
        e->destroy();
        delete e;
        e = nullptr;
        if (count >= maxDescNum)
          break;
      }
      if (count >= maxDescNum)
        break;
    }
    *outDescNum = count;
    return 0;
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("test failed: ") + e.what());
  }
  return -1;
}

} // extern "C"
