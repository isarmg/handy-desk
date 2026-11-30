/**
 * @file src/nvhttp.cpp
 * @brief Definitions for the XSCC stream launch server.
 */
// macros
#define BOOST_BIND_GLOBAL_PLACEHOLDERS

// standard includes
#include <algorithm>
#include <chrono>
#include <cstdint>
#include <filesystem>
#include <format>
#include <fstream>
#include <iterator>
#include <limits>
#include <mutex>
#include <optional>
#include <string>
#include <unordered_set>
#include <utility>

// lib includes
#include <boost/algorithm/string/case_conv.hpp>
#include <boost/algorithm/string/predicate.hpp>
#include <boost/asio/ssl/context.hpp>
#include <boost/asio/ssl/context_base.hpp>
#include <boost/property_tree/json_parser.hpp>
#include <boost/property_tree/ptree.hpp>
#include <openssl/pem.h>
#include <Simple-Web-Server/server_https.hpp>

// local includes
#include "config.h"
#include "display_device.h"
#include "globals.h"
#include "logging.h"
#include "network.h"
#include "nvhttp.h"
#include "platform/common.h"
#include "rtsp.h"
#include "utility.h"
#include "uuid.h"
#include "video.h"

using namespace std::literals;

namespace nvhttp {

  namespace fs = std::filesystem;
  namespace pt = boost::property_tree;

  // The negative fourth version component selects Sunshine features in Moonlight.
  constexpr auto APP_VERSION = "7.1.431.-1";
  constexpr auto GFE_VERSION = "3.23.0.74";
  constexpr auto desktop_app_id = 1;
  constexpr auto stereo_surround_flags = (3 << 16) | 2;
  // The embedded client uses H.264. NVENC supports dimensions up to 4096 for H.264.
  constexpr std::int64_t max_h264_dimension = 4096;
  constexpr std::int64_t max_stream_fps = 120;

  crypto::cert_chain_t cert_chain;  ///< Enabled paired-client certificates accepted by Sunshine's GameStream HTTPS server.

  /**
   * @brief Get the mutex protecting paired-client authorization state.
   *
   * @return Mutex serializing paired-client state and certificate authorization changes.
   */
  std::mutex &client_auth_mutex() {
    static std::mutex mutex;
    return mutex;
  }

  /**
   * @brief Simple-Web-Server HTTPS backend configured for Sunshine certificate handling.
   */
  class SunshineHTTPS: public SimpleWeb::HTTPS {
  public:
    /**
     * @brief Construct an HTTPS connection using Sunshine's TLS context.
     *
     * @param io_context Boost.Asio context used for network operations.
     * @param ctx TLS context configured with Sunshine's certificate and key.
     */
    SunshineHTTPS(boost::asio::io_context &io_context, boost::asio::ssl::context &ctx):
        SimpleWeb::HTTPS(io_context, ctx) {
    }

    virtual ~SunshineHTTPS() {
      // Gracefully shutdown the TLS connection
      SimpleWeb::error_code ec;
      shutdown(ec);
    }
  };

  /**
   * @brief HTTPS server backend that adds Sunshine's client-certificate verification.
   */
  class SunshineHTTPSServer: public SimpleWeb::ServerBase<SunshineHTTPS> {
  public:
    /**
     * @brief Initialize the HTTPS server with Sunshine's certificate and key files.
     *
     * @param certification_file Path to the server certificate file.
     * @param private_key_file Path to the matching private key file.
     */
    SunshineHTTPSServer(const std::string &certification_file, const std::string &private_key_file):
        ServerBase<SunshineHTTPS>::ServerBase(443),
        context(boost::asio::ssl::context::tls_server) {
      // Disabling TLS 1.0 and 1.1 (see RFC 8996)
      context.set_options(boost::asio::ssl::context::no_tlsv1);
      context.set_options(boost::asio::ssl::context::no_tlsv1_1);
      context.use_certificate_chain_file(certification_file);
      context.use_private_key_file(private_key_file, boost::asio::ssl::context::pem);
    }

    std::function<int(SSL *)> verify;  ///< Callback that validates a client's TLS certificate after handshake.
    std::function<void(std::shared_ptr<Response>, std::shared_ptr<Request>)> on_verify_failed;  ///< Handler used to reject requests when client verification fails.

  protected:
    boost::asio::ssl::context context;  ///< TLS server context configured with Sunshine's certificate and protocol policy.

    /**
     * @brief Enable client-certificate verification after the listening socket is bound.
     */
    void after_bind() override {
      if (verify) {
        context.set_verify_mode(boost::asio::ssl::verify_peer | boost::asio::ssl::verify_fail_if_no_peer_cert | boost::asio::ssl::verify_client_once);
        context.set_verify_callback([](int verified, boost::asio::ssl::verify_context &ctx) {
          // To respond with an error message, a connection must be established
          return 1;
        });
      }
    }

    // This is Server<HTTPS>::accept() with SSL validation support added
    /**
     * @brief Accept a pending connection and arm the server for the next client.
     */
    void accept() override {
      auto connection = create_connection(*io_service, context);

      acceptor->async_accept(connection->socket->lowest_layer(), [this, connection](const SimpleWeb::error_code &ec) {
        auto lock = connection->handler_runner->continue_lock();
        if (!lock) {
          return;
        }

        if (ec != SimpleWeb::error::operation_aborted) {
          this->accept();
        }

        auto session = std::make_shared<Session>(config.max_request_streambuf_size, connection);

        if (!ec) {
          boost::asio::ip::tcp::no_delay option(true);
          SimpleWeb::error_code ec;
          session->connection->socket->lowest_layer().set_option(option, ec);

          session->connection->set_timeout(config.timeout_request);
          session->connection->socket->async_handshake(boost::asio::ssl::stream_base::server, [this, session](const SimpleWeb::error_code &ec) {
            session->connection->cancel_timeout();
            auto lock = session->connection->handler_runner->continue_lock();
            if (!lock) {
              return;
            }
            if (!ec) {
              if (verify && !verify(session->connection->socket->native_handle())) {
                this->write(session, on_verify_failed);
              } else {
                this->read(session);
              }
            } else if (this->on_error) {
              this->on_error(session->request, ec);
            }
          });
        } else if (this->on_error) {
          this->on_error(session->request, ec);
        }
      });
    }
  };

  /**
   * @brief Certificate entry associated with a client name and UUID.
   */
  struct named_cert_t {
    std::string name;  ///< Human-readable name for this item.
    std::string uuid;  ///< Persistent Moonlight client UUID associated with the certificate.
    std::string cert;  ///< Certificate PEM string or path.
    bool enabled = true;  ///< Whether this persisted client entry may connect.
    std::shared_ptr<rtsp_stream::client_authorization_t> stream_authorization;

    void revoke_streams() {
      if (stream_authorization) {
        stream_authorization->revoke();
        stream_authorization.reset();
      }
    }
  };

  /**
   * @brief Persisted pairing data for one Moonlight client.
   */
  struct client_t {
    std::vector<named_cert_t> named_devices;  ///< Persisted Moonlight clients allowed to pair or reconnect.
  };

  client_t client_root;  ///< In-memory representation of XSCC-provisioned client certificates.
  bool client_registry_valid = true;
  std::atomic<uint32_t> session_id_counter;  ///< Monotonic counter used to allocate GameStream session IDs.

  /**
   * @brief Shared HTTPS response object passed to stream launch handlers.
   */
  using resp_https_t = std::shared_ptr<typename SimpleWeb::ServerBase<SunshineHTTPS>::Response>;
  /**
   * @brief Shared HTTPS request object received by stream launch handlers.
   */
  using req_https_t = std::shared_ptr<typename SimpleWeb::ServerBase<SunshineHTTPS>::Request>;
  /**
   * @brief Persist the current state to its backing store.
   */
  bool save_state() {
    if (config::sunshine.flags[config::flag::FRESH_STATE]) {
      return true;
    }

    const fs::path state {config::nvhttp.file_state};
    auto temporary = state;
    temporary += ".tmp-" + uuid_util::uuid_t::generate().string();
    const auto cleanup = util::fail_guard([&]() {
      std::error_code error;
      fs::remove(temporary, error);
    });

    try {
      pt::ptree root;
      if (fs::exists(state)) {
        pt::read_json(state.string(), root);
      }
      root.erase("root");

      pt::ptree clients;
      for (const auto &entry : client_root.named_devices) {
        pt::ptree node;
        node.put("name", entry.name);
        node.put("cert", entry.cert);
        node.put("uuid", entry.uuid);
        node.put("enabled", entry.enabled);
        clients.push_back({"", std::move(node)});
      }
      root.add_child("root.named_devices", std::move(clients));

      std::ofstream output {temporary, std::ios::binary | std::ios::trunc};
      if (!output) {
        BOOST_LOG(error) << "Couldn't create the client registry";
        return false;
      }
      fs::permissions(temporary, fs::perms::owner_read | fs::perms::owner_write, fs::perm_options::replace);
      pt::write_json(output, root);
      output.close();
      if (!output) {
        BOOST_LOG(error) << "Couldn't finish writing the client registry";
        return false;
      }
      fs::rename(temporary, state);
      return true;
    } catch (const std::exception &e) {
      BOOST_LOG(error) << "Couldn't store the client registry: "sv << e.what();
      return false;
    }
  }

  bool is_valid_client_name(std::string_view name) {
    return !name.empty() && name.size() <= MAX_CLIENT_NAME_SIZE && std::ranges::none_of(name, [](unsigned char ch) {
      return ch < 0x20 || ch == 0x7f;
    });
  }

  bool is_valid_certificate_sha256(std::string_view digest) {
    return digest.size() == 64 && std::ranges::all_of(digest, [](char ch) {
      return (ch >= '0' && ch <= '9') || (ch >= 'a' && ch <= 'f');
    });
  }

  crypto::x509_t parse_client_certificate(std::string_view pem) {
    constexpr auto begin = "-----BEGIN CERTIFICATE-----"sv;
    constexpr auto end = "-----END CERTIFICATE-----"sv;
    constexpr auto whitespace = " \t\r\n"sv;
    if (pem.size() > MAX_CLIENT_CERTIFICATE_PEM_SIZE) {
      return {};
    }
    const auto first = pem.find_first_not_of(whitespace);
    if (first == std::string_view::npos) {
      return {};
    }
    pem = pem.substr(first, pem.find_last_not_of(whitespace) - first + 1);
    if (!pem.starts_with(begin) || !pem.ends_with(end) ||
        pem.find(begin, begin.size()) != std::string_view::npos ||
        pem.find(end) != pem.size() - end.size()) {
      return {};
    }
    const auto payload = pem.substr(begin.size(), pem.size() - begin.size() - end.size());
    if (payload.empty() || !std::ranges::all_of(payload, [](char ch) {
          return std::string_view {"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/= \t\r\n"}.find(ch) != std::string_view::npos;
        })) {
      return {};
    }

    crypto::bio_t bio {BIO_new_mem_buf(pem.data(), static_cast<int>(pem.size()))};
    unsigned char *der = nullptr;
    long der_size = 0;
    const auto release_der = util::fail_guard([&]() {
      OPENSSL_free(der);
    });
    if (!bio || PEM_bytes_read_bio(&der, &der_size, nullptr, PEM_STRING_X509, bio.get(), nullptr, nullptr) != 1 || der_size <= 0) {
      return {};
    }

    const unsigned char *cursor = der;
    crypto::x509_t certificate {d2i_X509(nullptr, &cursor, der_size)};
    if (!certificate || cursor != der + der_size || !X509_get0_pubkey(certificate.get())) {
      return {};
    }
    return certificate;
  }

  std::string canonical_certificate_pem(std::string_view pem) {
    auto certificate = parse_client_certificate(pem);
    return certificate ? crypto::pem(certificate) : std::string {};
  }

  std::string certificate_sha256(const X509 *certificate) {
    crypto::sha256_t digest;
    unsigned int length = 0;
    if (!certificate || X509_digest(certificate, EVP_sha256(), digest.data(), &length) != 1 || length != digest.size()) {
      return {};
    }
    auto fingerprint = util::hex_vec(digest, true);
    boost::to_lower(fingerprint);
    return fingerprint;
  }

  bool is_valid_client_uuid(std::string_view uuid) {
    if (uuid.size() != 36) {
      return false;
    }
    bool non_nil = false;
    for (std::size_t index = 0; index < uuid.size(); ++index) {
      const auto ch = uuid[index];
      if (index == 8 || index == 13 || index == 18 || index == 23) {
        if (ch != '-') {
          return false;
        }
      } else if (std::string_view {"0123456789abcdefABCDEF"}.find(ch) == std::string_view::npos) {
        return false;
      } else if (ch != '0') {
        non_nil = true;
      }
    }
    return non_nil;
  }

  bool is_valid_client_registry(const client_t &registry) {
    std::unordered_set<std::string_view> certificates;
    std::unordered_set<std::string> uuids;
    for (const auto &client : registry.named_devices) {
      if (client.cert.empty() || !is_valid_client_name(client.name) || !is_valid_client_uuid(client.uuid) ||
          !certificates.insert(client.cert).second || !uuids.insert(boost::to_lower_copy(client.uuid)).second) {
        return false;
      }
    }
    return true;
  }

  /**
   * @brief Rebuild the GameStream trust stores from enabled paired-client records.
   *
   * @note The caller must hold `client_auth_mutex()`.
   */
  void rebuild_client_cert_chain() {
    cert_chain.clear();
    for (const auto &named_cert : client_root.named_devices) {
      if (!named_cert.enabled) {
        continue;
      }

      auto certificate = crypto::x509(named_cert.cert);
      if (!certificate) {
        BOOST_LOG(warning) << "Ignoring invalid paired-client certificate"sv;
        continue;
      }

      cert_chain.add(std::move(certificate));
    }
  }

  /**
   * @brief Check whether a certificate exactly matches an enabled paired-client record.
   *
   * @param serialized Canonical PEM of the verified client certificate.
   * @return `true` only when exactly one matching paired-client record is enabled.
   * @note The caller must hold `client_auth_mutex()`.
   */
  bool is_client_enabled(std::string_view serialized) {
    bool matched = false;
    for (const auto &named_cert : client_root.named_devices) {
      if (serialized != named_cert.cert) {
        continue;
      }

      if (matched || !named_cert.enabled) {
        return false;
      }
      matched = true;
    }
    return matched;
  }

  /**
   * @brief Verify a client certificate against the exact enabled paired identity.
   *
   * @param certificate Parsed client certificate presented during the TLS handshake.
   * @return `nullptr` when authorized, otherwise a non-sensitive error string.
   * @note The caller must hold `client_auth_mutex()`.
   */
  const char *verify_client_certificate(crypto::x509_t &certificate) {
    if (const auto verification_error = cert_chain.verify(certificate.get()); verification_error) {
      return verification_error;
    }
    return is_client_enabled(crypto::pem(certificate)) ? nullptr : "Client certificate identity is not enabled";
  }

  struct stream_client_t {
    std::string certificate;
    std::string name;
    std::shared_ptr<const rtsp_stream::client_authorization_t> authorization;

    bool authorized() const {
      return authorization && authorization->valid();
    }
  };

  std::optional<stream_client_t> verified_stream_client(crypto::x509_t certificate) {
    if (!certificate) {
      return {};
    }

    std::lock_guard lock {client_auth_mutex()};
    if (const auto error = verify_client_certificate(certificate); error) {
      BOOST_LOG(warning) << "SSL Verification error :: "sv << error;
      return {};
    }

    auto pem = crypto::pem(certificate);
    const auto client = std::ranges::find(client_root.named_devices, pem, &named_cert_t::cert);
    if (client == client_root.named_devices.end()) {
      return {};
    }
    return stream_client_t {std::move(pem), client->name, client->stream_authorization};
  }

  std::optional<stream_client_t> verified_stream_client(SSL *ssl) {
    return verified_stream_client(crypto::x509_t {
#if OPENSSL_VERSION_MAJOR >= 3
      SSL_get1_peer_certificate(ssl)
#else
      SSL_get_peer_certificate(ssl)
#endif
    });
  }

  /// Resolve the certificate from the connection that actually carried the request.
  std::optional<stream_client_t> verified_stream_client(const req_https_t &request) {
    const auto socket = request->connection_socket();
    return socket ? verified_stream_client(socket->native_handle()) : std::nullopt;
  }

  /**
   * @brief Load state from its backing store.
   */
  void load_state() {
    std::lock_guard lock {client_auth_mutex()};
    for (auto &entry : client_root.named_devices) {
      entry.revoke_streams();
    }
    client_root = {};
    cert_chain.clear();
    client_registry_valid = false;

    try {
      pt::ptree tree;
      if (fs::exists(config::nvhttp.file_state)) {
        pt::read_json(config::nvhttp.file_state, tree);
      }

      const auto root = tree.get_child_optional("root");
      if (!root) {
        client_registry_valid = true;
        return;
      }

      client_t registry;
      if (const auto rows = root->get_child_optional("named_devices")) {
        if (!rows->data().empty()) {
          BOOST_LOG(error) << "Invalid client registry";
          return;
        }
        for (const auto &[key, row] : *rows) {
          if (!key.empty()) {
            BOOST_LOG(error) << "Invalid client registry entry";
            return;
          }
          registry.named_devices.push_back({
            .name = row.get<std::string>("name"),
            .uuid = row.get<std::string>("uuid"),
            .cert = canonical_certificate_pem(row.get<std::string>("cert")),
            .enabled = row.get<bool>("enabled"),
          });
        }
      }
      if (!is_valid_client_registry(registry)) {
        BOOST_LOG(error) << "Invalid or duplicate identities in the client registry";
        return;
      }
      client_root = std::move(registry);
      rebuild_client_cert_chain();
      client_registry_valid = true;
    } catch (const std::exception &e) {
      BOOST_LOG(error) << "Couldn't load the client registry: "sv << e.what();
    }
  }

  client_registration_t register_client_certificate(std::string_view name, std::string_view certificate_pem, std::string_view expected_sha256) {
    using enum client_registration_status_e;
    if (!is_valid_client_name(name) || !is_valid_certificate_sha256(expected_sha256)) {
      return {invalid, {}};
    }
    auto certificate = parse_client_certificate(certificate_pem);
    if (!certificate || certificate_sha256(certificate.get()) != expected_sha256) {
      return {invalid, {}};
    }
    auto canonical_pem = crypto::pem(certificate);
    if (canonical_pem.empty()) {
      return {invalid, {}};
    }

    std::lock_guard lock {client_auth_mutex()};
    if (!client_registry_valid || !is_valid_client_registry(client_root)) {
      return {rejected, {}};
    }
    const auto existing = std::ranges::find(client_root.named_devices, canonical_pem, &named_cert_t::cert);
    if (existing != client_root.named_devices.end()) {
      return existing->enabled ? client_registration_t {registered, existing->uuid} : client_registration_t {rejected, {}};
    }

    auto uuid = boost::to_lower_copy(uuid_util::uuid_t::generate().string());
    if (std::ranges::any_of(client_root.named_devices, [&](const auto &client) { return boost::iequals(client.uuid, uuid); })) {
      return {rejected, {}};
    }
    client_root.named_devices.push_back({.name = std::string {name}, .uuid = uuid, .cert = std::move(canonical_pem)});
    if (!save_state()) {
      client_root.named_devices.pop_back();
      return {rejected, {}};
    }
    cert_chain.add(std::move(certificate));
    return {registered, std::move(uuid)};
  }

  void initialize_client_state() {
    if (!config::sunshine.flags[config::flag::FRESH_STATE]) {
      load_state();
    }
  }

  struct stream_request_t {
    std::uint16_t width;
    std::uint16_t height;
    std::uint16_t fps;
    std::string key_hex;
    std::int32_t key_id;
  };

  std::optional<std::int64_t> parse_integer(const nlohmann::json &value) {
    if (value.is_number_unsigned()) {
      const auto number = value.get<std::uint64_t>();
      if (number > static_cast<std::uint64_t>(std::numeric_limits<std::int64_t>::max())) {
        return {};
      }
      return static_cast<std::int64_t>(number);
    }
    if (value.is_number_integer()) {
      return value.get<std::int64_t>();
    }
    return {};
  }

  std::optional<stream_request_t> parse_stream_request(const req_https_t &request) {
    const auto [first, end] = request->header.equal_range("Content-Type");
    if (first == end || std::next(first) != end ||
        !SimpleWeb::case_insensitive_equal(first->second, "application/json")) {
      return {};
    }
    try {
      const auto body = nlohmann::json::parse(request->content);
      if (!body.is_object() || body.size() != 5) {
        return {};
      }
      const auto width = parse_integer(body.at("width"));
      const auto height = parse_integer(body.at("height"));
      const auto fps = parse_integer(body.at("fps"));
      const auto key_id = parse_integer(body.at("key_id"));
      const auto valid_dimension = [](std::optional<std::int64_t> value) {
        return value && *value > 0 && *value <= max_h264_dimension && *value % 2 == 0;
      };
      if (!valid_dimension(width) || !valid_dimension(height) || !fps || *fps <= 0 || *fps > max_stream_fps ||
          !key_id || *key_id < std::numeric_limits<std::int32_t>::min() ||
          *key_id > std::numeric_limits<std::int32_t>::max()) {
        return {};
      }
      auto key_hex = body.at("key_hex").get<std::string>();
      if (key_hex.size() != 32 || !std::ranges::all_of(key_hex, [](char ch) {
            return (ch >= '0' && ch <= '9') || (ch >= 'a' && ch <= 'f');
          })) {
        return {};
      }
      return stream_request_t {
        static_cast<std::uint16_t>(*width),
        static_cast<std::uint16_t>(*height),
        static_cast<std::uint16_t>(*fps),
        std::move(key_hex),
        static_cast<std::int32_t>(*key_id),
      };
    } catch (const nlohmann::json::exception &) {
      return {};
    }
  }

  std::shared_ptr<rtsp_stream::launch_session_t> make_launch_session(const stream_request_t &request, stream_client_t client) {
    auto launch = std::make_shared<rtsp_stream::launch_session_t>();
    launch->id = ++session_id_counter;
    launch->width = request.width;
    launch->height = request.height;
    launch->fps = request.fps;
    launch->appid = desktop_app_id;
    launch->surround_info = stereo_surround_flags;

    const auto key = util::from_hex_vec(request.key_hex, true);
    std::copy(key.cbegin(), key.cend(), std::back_inserter(launch->gcm_key));
    // The embedded Moonlight core negotiates encrypted RTSP.
    launch->rtsp_cipher = crypto::cipher::gcm_t {launch->gcm_key, false};
    launch->rtsp_url_scheme = "rtspenc://";
    launch->client_cert = std::move(client.certificate);
    launch->client_name = std::move(client.name);
    launch->client_authorization = std::move(client.authorization);

    unsigned char ping_payload[8];
    if (RAND_bytes(ping_payload, sizeof(ping_payload)) != 1 ||
        RAND_bytes(reinterpret_cast<unsigned char *>(&launch->control_connect_data), sizeof(launch->control_connect_data)) != 1) {
      return {};
    }
    launch->av_ping_payload = util::hex_vec(ping_payload);

    launch->iv.resize(16);
    const auto iv_prefix = util::endian::big<std::uint32_t>(static_cast<std::uint32_t>(request.key_id));
    const auto bytes = reinterpret_cast<const std::uint8_t *>(&iv_prefix);
    std::copy_n(bytes, sizeof(iv_prefix), launch->iv.begin());
    return launch;
  }

  void send_json(const resp_https_t &response, SimpleWeb::StatusCode status, const nlohmann::json &body) {
    response->close_connection_after_response = true;
    response->write(status, body.dump(), {{"Content-Type", "application/json"}});
  }

  void send_error(const resp_https_t &response, SimpleWeb::StatusCode status, std::string_view message) {
    send_json(response, status, {{"error", message}});
  }

  /**
   * @brief Get codec mode flags.
   *
   * @return Moonlight codec capability bitmask for the currently probed encoders.
   */
  uint32_t get_codec_mode_flags() {
    uint32_t codec_mode_flags = SCM_H264;
    if (video::last_encoder_probe_supported_yuv444_for_codec[0]) {
      codec_mode_flags |= SCM_H264_HIGH8_444;
    }
    if (video::active_hevc_mode >= 2) {
      codec_mode_flags |= SCM_HEVC;
      if (video::last_encoder_probe_supported_yuv444_for_codec[1]) {
        codec_mode_flags |= SCM_HEVC_REXT8_444;
      }
    }
    if (video::active_hevc_mode == 3 || video::active_hevc_mode == 5) {
      codec_mode_flags |= SCM_HEVC_MAIN10;
    }
    if ((video::active_hevc_mode == 4 || video::active_hevc_mode == 5) && video::last_encoder_probe_supported_yuv444_for_codec[1]) {
      codec_mode_flags |= SCM_HEVC_REXT10_444;
    }

    if (video::active_av1_mode >= 2) {
      codec_mode_flags |= SCM_AV1_MAIN8;
      if (video::last_encoder_probe_supported_yuv444_for_codec[2]) {
        codec_mode_flags |= SCM_AV1_HIGH8_444;
      }
    }
    if (video::active_av1_mode == 3 || video::active_av1_mode == 5) {
      codec_mode_flags |= SCM_AV1_MAIN10;
    }
    if ((video::active_av1_mode == 4 || video::active_av1_mode == 5) && video::last_encoder_probe_supported_yuv444_for_codec[2]) {
      codec_mode_flags |= SCM_AV1_HIGH10_444;
    }
    return codec_mode_flags;
  }

  nlohmann::json get_all_clients() {
    nlohmann::json named_cert_nodes = nlohmann::json::array();
    std::lock_guard lock {client_auth_mutex()};
    for (const auto &named_cert : client_root.named_devices) {
      auto digest = certificate_sha256(crypto::x509(named_cert.cert).get());
      if (digest.empty()) {
        continue;
      }
      nlohmann::json named_cert_node;
      named_cert_node["name"] = named_cert.name;
      named_cert_node["uuid"] = named_cert.uuid;
      named_cert_node["enabled"] = named_cert.enabled;
      named_cert_node["certificate_sha256"] = std::move(digest);
      named_cert_nodes.push_back(named_cert_node);
    }

    return named_cert_nodes;
  }

  void launch_stream(resp_https_t response, req_https_t request) {
    using SimpleWeb::StatusCode;
    auto client = verified_stream_client(request);
    if (!client || !client->authorized()) {
      send_error(response, StatusCode::client_error_unauthorized, "An active XSCC stream lease is required");
      return;
    }
    const auto stream_request = parse_stream_request(request);
    if (!stream_request) {
      send_error(response, StatusCode::client_error_bad_request, "Invalid stream request");
      return;
    }
    if (rtsp_stream::session_count() != 0 || rtsp_stream::has_sessions()) {
      send_error(response, StatusCode::client_error_conflict, "A desktop stream is already pending or active");
      return;
    }

    auto launch = make_launch_session(*stream_request, std::move(*client));
    if (!launch) {
      send_error(response, StatusCode::server_error_service_unavailable, "Unable to prepare the stream");
      return;
    }
    auto restore_display = util::fail_guard([]() {
      display_device::revert_configuration();
    });
    display_device::configure_display(config::video, *launch);
    if (video::probe_encoders()) {
      send_error(response, StatusCode::server_error_service_unavailable, "Unable to initialize desktop capture or encoding");
      return;
    }

    const auto rtsp_url = std::format(
      "{}{}:{}",
      launch->rtsp_url_scheme,
      net::addr_to_url_escaped_string(request->local_endpoint().address()),
      net::map_port(rtsp_stream::RTSP_SETUP_PORT)
    );
    if (!rtsp_stream::launch_session_raise(launch)) {
      if (!launch->authorized()) {
        send_error(response, StatusCode::client_error_unauthorized, "The XSCC stream lease expired");
      } else {
        send_error(response, StatusCode::server_error_service_unavailable, "Unable to queue the stream");
      }
      return;
    }
    restore_display.disable();
    send_json(response, StatusCode::success_ok, {
      {"app_version", APP_VERSION},
      {"gfe_version", GFE_VERSION},
      {"rtsp_url", rtsp_url},
      {"codec_modes", get_codec_mode_flags()},
    });
  }

  void start() {
    platf::set_thread_name("nvhttp");
    auto shutdown_event = mail::man->event<bool>(mail::shutdown);
    const auto port = net::map_port(PORT_HTTPS);

    SunshineHTTPSServer server {config::nvhttp.cert, config::nvhttp.pkey};
    server.verify = [](SSL *ssl) {
      return verified_stream_client(ssl).has_value();
    };
    server.on_verify_failed = [](resp_https_t response, req_https_t) {
      send_error(response, SimpleWeb::StatusCode::client_error_unauthorized, "The device certificate is not authorized");
    };
    for (const auto method : {"GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"}) {
      server.default_resource[method] = [](resp_https_t response, req_https_t) {
        send_error(response, SimpleWeb::StatusCode::client_error_not_found, "Unknown stream endpoint");
      };
    }
    server.resource["^/xscc/stream$"]["POST"] = launch_stream;
    server.config.max_request_streambuf_size = 4096;
    server.config.reuse_address = true;
    server.config.address = net::get_bind_address(net::af_from_enum_string(config::sunshine.address_family));
    server.config.port = port;

    std::jthread https {[&]() {
      try {
        platf::set_thread_name("xscc-stream");
        server.start();
      } catch (const boost::system::system_error &error) {
        if (!shutdown_event->peek()) {
          BOOST_LOG(fatal) << "Couldn't start the XSCC stream listener on port "sv << port << ": "sv << error.what();
          shutdown_event->raise(true);
        }
      }
    }};
    shutdown_event->view();
    server.stop();
    https.join();
  }

#ifdef SUNSHINE_TESTS
  void erase_all_clients() {
    std::lock_guard lock {client_auth_mutex()};
    for (auto &entry : client_root.named_devices) {
      entry.revoke_streams();
    }
    client_root = {};
    cert_chain.clear();
    save_state();
  }

  bool unpair_client(const std::string_view uuid) {
    std::lock_guard lock {client_auth_mutex()};
    bool removed = false;
    for (auto it = client_root.named_devices.begin(); it != client_root.named_devices.end();) {
      if ((*it).uuid == uuid) {
        it->revoke_streams();
        it = client_root.named_devices.erase(it);
        removed = true;
      } else {
        ++it;
      }
    }

    rebuild_client_cert_chain();
    save_state();
    return removed;
  }
#endif

  bool set_client_enabled(const std::string_view uuid, bool enabled) {
    std::lock_guard lock {client_auth_mutex()};
    for (auto &named_cert : client_root.named_devices) {
      if (boost::iequals(named_cert.uuid, uuid)) {
        if (!enabled) {
          named_cert.revoke_streams();
        }
        named_cert.enabled = enabled;
        rebuild_client_cert_chain();
        return save_state();
      }
    }
    return false;
  }

  bool set_stream_lease(const std::string_view uuid, std::chrono::milliseconds lifetime) {
    if (lifetime < 0ms || lifetime > MAX_XSCC_LEASE) {
      return false;
    }

    std::lock_guard lock {client_auth_mutex()};
    const auto client = std::ranges::find_if(client_root.named_devices, [&](const auto &named_cert) {
      return boost::iequals(named_cert.uuid, uuid);
    });
    if (client == client_root.named_devices.end()) {
      return false;
    }
    if (lifetime == 0ms) {
      client->revoke_streams();
      return true;
    }
    auto certificate = crypto::x509(client->cert);
    if (!certificate || verify_client_certificate(certificate)) {
      return false;
    }
    if (!client->stream_authorization || !client->stream_authorization->renew(lifetime)) {
      client->stream_authorization = std::make_shared<rtsp_stream::client_authorization_t>(lifetime);
    }
    return true;
  }

  /**
   * @brief Get cert by UUID.
   */
  std::string get_cert_by_uuid(const std::string_view uuid) {
    std::lock_guard lock {client_auth_mutex()};
    for (const auto &named_cert : client_root.named_devices) {
      if (boost::iequals(named_cert.uuid, uuid)) {
        return named_cert.cert;
      }
    }
    return {};
  }

#ifdef SUNSHINE_TESTS
  namespace test_support {
    void reset_client_state() {
      std::lock_guard lock {client_auth_mutex()};
      client_root = {};
      cert_chain.clear();
      client_registry_valid = true;
    }

    std::string add_client(const std::string &name, std::string cert, bool enabled) {
      auto canonical = canonical_certificate_pem(cert);
      if (canonical.empty()) {
        return {};
      }
      std::lock_guard lock {client_auth_mutex()};
      auto uuid = uuid_util::uuid_t::generate().string();
      client_root.named_devices.push_back({.name = name, .uuid = uuid, .cert = std::move(canonical), .enabled = enabled});
      rebuild_client_cert_chain();
      save_state();
      return uuid;
    }

    bool authorize_client_certificate(const std::string_view cert) {
      auto certificate = crypto::x509(cert);
      if (!certificate) {
        return false;
      }

      std::lock_guard lock {client_auth_mutex()};
      return verify_client_certificate(certificate) == nullptr;
    }

    std::shared_ptr<const rtsp_stream::client_authorization_t> stream_authorization(std::string_view cert) {
      const auto client = verified_stream_client(crypto::x509(cert));
      return client ? client->authorization : nullptr;
    }

    void reload_client_state() {
      load_state();
    }
  }  // namespace test_support
#endif
}  // namespace nvhttp
