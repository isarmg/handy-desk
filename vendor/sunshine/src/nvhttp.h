/**
 * @file src/nvhttp.h
 * @brief Declarations for the Handy Desk stream launch server.
 */
// macros
#pragma once

// standard includes
#include <chrono>
#include <cstddef>
#include <memory>
#include <string>
#include <string_view>

// lib includes
#include <nlohmann/json.hpp>

// local includes
#include "crypto.h"

namespace rtsp_stream {
  class client_authorization_t;
}

/**
 * @brief Contains all the functions and variables related to the Handy Desk stream launch server.
 */
namespace nvhttp {

  /**
   * @brief The HTTPS port, as a difference from the config port.
   */
  constexpr auto PORT_HTTPS = -5;

  constexpr std::size_t MAX_CLIENT_NAME_SIZE = 128;
  constexpr std::size_t MAX_CLIENT_CERTIFICATE_PEM_SIZE = 16 * 1024;

  constexpr auto MAX_STREAM_LEASE = std::chrono::milliseconds {5000};

  /**
   * @brief Start the nvhttp server.
   * @examples
   * nvhttp::start();
   * @examples_end
   */
  void start();

  /// Load persisted client authorization before starting the stream listener.
  void initialize_client_state();

  enum class client_registration_status_e {
    invalid,
    rejected,
    registered,
  };

  struct client_registration_t {
    client_registration_status_e status;
    std::string uuid;
  };

  /// Provision the exact X.509 identity verified by Handy Desk.
  client_registration_t register_client_certificate(std::string_view name, std::string_view certificate_pem, std::string_view expected_sha256);

  /// Validate a canonical lower-case SHA-256 certificate fingerprint.
  bool is_valid_certificate_sha256(std::string_view digest);

  /**
   * @brief Enable or disable a client.
   * @param uuid The UUID of the client.
   * @param enabled Whether the client should be enabled.
   * @return true if the client was found and updated.
   */
  bool set_client_enabled(std::string_view uuid, bool enabled);

  /// Update a paired client's in-memory Handy Desk stream lease. Zero revokes it.
  bool set_stream_lease(std::string_view uuid, std::chrono::milliseconds lifetime);
  /**
   * @brief Get cert by UUID.
   *
   * @param uuid Client UUID being looked up or removed.
   * @return PEM certificate for the paired client, or an empty string when unknown.
   */
  std::string get_cert_by_uuid(std::string_view uuid);

  /**
   * @brief Get all paired clients.
   * @return The list of all paired clients.
   * @examples
   * nlohmann::json clients = nvhttp::get_all_clients();
   * @examples_end
   */
  nlohmann::json get_all_clients();

#ifdef SUNSHINE_TESTS
  /**
   * @brief Remove single client.
   * @param uuid The UUID of the client to remove.
   * @examples
   * nvhttp::unpair_client("4D7BB2DD-5704-A405-B41C-891A022932E1");
   * @examples_end
   *
   * @return True when the client entry was found and removed.
   */
  bool unpair_client(std::string_view uuid);

  /**
   * @brief Remove all paired clients.
   * @examples
   * nvhttp::erase_all_clients();
   * @examples_end
   */
  void erase_all_clients();

  /**
   * @brief Test-only accessors for paired-client authorization state.
   */
  namespace test_support {
    /**
     * @brief Clear in-memory paired-client records without changing persisted state.
     */
    void reset_client_state();

    /**
     * @brief Add a paired-client record for authorization tests.
     *
     * @param name Human-readable client name.
     * @param cert PEM-encoded client certificate.
     * @param enabled Whether the client may connect.
     * @return Persistent UUID for the added client, or an empty string when invalid.
     */
    std::string add_client(const std::string &name, std::string cert, bool enabled);

    /**
     * @brief Run the production certificate authorization checks against PEM input.
     *
     * @param cert PEM-encoded certificate presented by a client.
     * @return `true` when the exact certificate belongs to one enabled paired client.
     */
    bool authorize_client_certificate(std::string_view cert);

    /// Capture the pairing generation used to authorize a GameStream launch.
    std::shared_ptr<const rtsp_stream::client_authorization_t> stream_authorization(std::string_view cert);

    /**
     * @brief Reload paired-client authorization state from the configured state file.
     */
    void reload_client_state();
  }  // namespace test_support
#endif
}  // namespace nvhttp
