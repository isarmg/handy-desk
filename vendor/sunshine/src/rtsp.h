/**
 * @file src/rtsp.h
 * @brief Declarations for RTSP streaming.
 */
#pragma once

// standard includes
#include <atomic>
#include <chrono>
#include <mutex>

// local includes
#include "crypto.h"
#include "thread_safe.h"

namespace rtsp_stream {
  constexpr auto RTSP_SETUP_PORT = 21;  ///< GameStream base-port offset used for the RTSP setup listener.

  /// One Handy Desk lease generation shared by the launch and its owner.
  class client_authorization_t {
    using clock = std::chrono::steady_clock;
    using ticks = clock::duration::rep;

  public:
    explicit client_authorization_t(std::chrono::milliseconds lifetime):
        expires_at((clock::now() + lifetime).time_since_epoch().count()) {}

    bool valid() const {
      const auto deadline = expires_at.load(std::memory_order_acquire);
      return clock::now().time_since_epoch().count() < deadline;
    }

    std::unique_lock<std::mutex> lock_activation() const {
      std::unique_lock lock {activation_mutex};
      if (!valid()) {
        lock.unlock();
      }
      return lock;
    }

    bool renew(std::chrono::milliseconds lifetime) {
      std::lock_guard lock {activation_mutex};
      const auto now = clock::now();
      if (now.time_since_epoch().count() >= expires_at.load(std::memory_order_relaxed)) {
        return false;
      }
      expires_at.store((now + lifetime).time_since_epoch().count(), std::memory_order_release);
      return true;
    }

    void revoke() {
      std::lock_guard lock {activation_mutex};
      expires_at.store(clock::time_point::min().time_since_epoch().count(), std::memory_order_release);
    }

  private:
    mutable std::mutex activation_mutex;
    std::atomic<ticks> expires_at;
  };

  /**
   * @brief RTSP launch session state shared with stream setup.
   */
  struct launch_session_t {
    uint32_t id;  ///< RTSP launch-session identifier assigned before stream startup.

    crypto::aes_t gcm_key;  ///< AES-GCM key negotiated for encrypted RTSP messages.
    std::uint32_t key_id;  ///< Base audio encryption IV supplied by the client.

    std::string av_ping_payload;  ///< AV ping payload.
    uint32_t control_connect_data;  ///< Client-provided token used when connecting the control channel.

    int width;  ///< Frame or display width in pixels.
    int height;  ///< Frame or display height in pixels.
    int fps;  ///< Requested video frame rate.
    bool enable_hdr;  ///< Whether HDR streaming is requested.
    bool enable_sops;  ///< Whether sequence output protection is requested.

    crypto::cipher::gcm_t rtsp_cipher;
    uint32_t rtsp_iv_counter;  ///< Counter value mixed into encrypted RTSP IVs.
    std::string client_cert;  ///< PEM certificate for the paired Moonlight client.
    std::shared_ptr<const client_authorization_t> client_authorization;  ///< Pairing that authorized this launch.

    bool authorized() const {
      return client_authorization && client_authorization->valid();
    }
  };

  /**
   * @brief Queue a launch session until the RTSP client connects.
   *
   * @param launch_session Session state prepared by the GameStream launch handler.
   * @return Whether the authorized launch was queued.
   */
  bool launch_session_raise(std::shared_ptr<launch_session_t> launch_session);

  /**
   * @brief Clear state for the specified launch session.
   * @param launch_session_id The ID of the session to clear.
   */
  void launch_session_clear(uint32_t launch_session_id);

  /**
   * @brief Get the number of active sessions.
   * @return Count of active sessions.
   */
  int session_count();

  /// Whether any active or pending sessions still use the application's display.
  bool has_sessions();

  /**
   * @brief Terminate active and pending sessions associated with a client certificate.
   *
   * @param cert Certificate data or object used by the operation.
   * @return Whether any sessions belonged to that certificate.
   */
  bool terminate_sessions_by_cert(std::string_view cert);

  /**
   * @brief Runs the RTSP server loop.
   */
  void start();
}  // namespace rtsp_stream
