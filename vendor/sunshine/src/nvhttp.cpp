/**
 * @file src/nvhttp.cpp
 * @brief Definitions for the nvhttp (GameStream) server.
 */
// macros
#define BOOST_BIND_GLOBAL_PLACEHOLDERS

// standard includes
#include <algorithm>
#include <chrono>
#include <filesystem>
#include <fstream>
#include <format>
#include <mutex>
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
#include <boost/property_tree/xml_parser.hpp>
#include <openssl/pem.h>
#include <Simple-Web-Server/server_http.hpp>

// local includes
#include "config.h"
#include "display_device.h"
#include "globals.h"
#include "httpcommon.h"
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

  static constexpr std::string_view EMPTY_PROPERTY_TREE_ERROR_MSG = "Property tree is empty. Probably, control flow got interrupted by an unexpected C++ exception. This is a bug in Sunshine. Moonlight-qt will report Malformed XML (missing root element)."sv;

  namespace fs = std::filesystem;
  namespace pt = boost::property_tree;

  constexpr auto desktop_app_id = 1;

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
    std::function<void(std::shared_ptr<Response>, std::shared_ptr<Request>)> on_verify_failed;  ///< Handler used to reject GameStream requests when client verification fails.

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
   * @brief HTTPS server type used for GameStream endpoints requiring TLS.
   */
  using https_server_t = SunshineHTTPSServer;
  /**
   * @brief Plain HTTP server type used for GameStream endpoints without TLS.
   */
  using http_server_t = SimpleWeb::Server<SimpleWeb::HTTP>;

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
   * @brief Case-insensitive map used for HTTP headers and query parameters.
   */
  using args_t = SimpleWeb::CaseInsensitiveMultimap;
  /**
   * @brief Shared HTTPS response object passed to GameStream handlers.
   */
  using resp_https_t = std::shared_ptr<typename SimpleWeb::ServerBase<SunshineHTTPS>::Response>;
  /**
   * @brief Shared HTTPS request object received by GameStream handlers.
   */
  using req_https_t = std::shared_ptr<typename SimpleWeb::ServerBase<SunshineHTTPS>::Request>;
  /**
   * @brief Shared HTTP response object passed to redirect and discovery handlers.
   */
  using resp_http_t = std::shared_ptr<typename SimpleWeb::ServerBase<SimpleWeb::HTTP>::Response>;
  /**
   * @brief Shared HTTP request object received by redirect and discovery handlers.
   */
  using req_http_t = std::shared_ptr<typename SimpleWeb::ServerBase<SimpleWeb::HTTP>::Request>;

  /**
   * @brief Read a named query argument from the HTTP request map.
   *
   * @param args Parsed query-string argument map.
   * @param name Query parameter name to read.
   * @param default_value Value returned when the parameter is absent.
   * @return Query parameter value, default value, or an empty string.
   */
  std::string get_arg(const args_t &args, const char *name, const char *default_value = nullptr) {
    auto it = args.find(name);
    if (it == std::end(args)) {
      if (default_value != nullptr) {
        return std::string(default_value);
      }

      throw std::out_of_range(name);
    }
    return it->second;
  }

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
      root.put("root.uniqueid", http::unique_id);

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
        http::unique_id = uuid_util::uuid_t::generate().string();
        client_registry_valid = true;
        return;
      }

      http::unique_id = root->get<std::string>("uniqueid");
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

  /**
   * @brief Create launch session.
   *
   * @param host_audio Host audio.
   * @param args Arguments forwarded to the callable or parser.
   * @param client Verified request peer and the authorization for its pairing.
   * @return Constructed launch session object.
   */
  std::shared_ptr<rtsp_stream::launch_session_t> make_launch_session(bool host_audio, const args_t &args, stream_client_t client) {
    auto launch_session = std::make_shared<rtsp_stream::launch_session_t>();

    launch_session->id = ++session_id_counter;

    auto rikey = util::from_hex_vec(get_arg(args, "rikey"), true);
    std::copy(rikey.cbegin(), rikey.cend(), std::back_inserter(launch_session->gcm_key));

    launch_session->host_audio = host_audio;
    std::stringstream mode = std::stringstream(get_arg(args, "mode", "0x0x0"));
    // Split mode by the char "x", to populate width/height/fps
    int x = 0;
    std::string segment;
    while (std::getline(mode, segment, 'x')) {
      if (x == 0) {
        launch_session->width = atoi(segment.c_str());
      }
      if (x == 1) {
        launch_session->height = atoi(segment.c_str());
      }
      if (x == 2) {
        launch_session->fps = atoi(segment.c_str());
      }
      x++;
    }
    launch_session->unique_id = (get_arg(args, "uniqueid", "unknown"));
    launch_session->appid = (int) util::from_view(get_arg(args, "appid", "unknown"));
    launch_session->enable_sops = util::from_view(get_arg(args, "sops", "0"));
    launch_session->surround_info = (int) util::from_view(get_arg(args, "surroundAudioInfo", "196610"));
    launch_session->surround_params = (get_arg(args, "surroundParams", ""));
    launch_session->continuous_audio = util::from_view(get_arg(args, "continuousAudio", "0"));
    launch_session->gcmap = (int) util::from_view(get_arg(args, "gcmap", "0"));
    launch_session->enable_hdr = util::from_view(get_arg(args, "hdrMode", "0"));

    // Encrypted RTSP is enabled with client reported corever >= 1
    auto corever = util::from_view(get_arg(args, "corever", "0"));
    if (corever >= 1) {
      launch_session->rtsp_cipher = crypto::cipher::gcm_t {
        launch_session->gcm_key,
        false
      };
      launch_session->rtsp_iv_counter = 0;
    }
    launch_session->rtsp_url_scheme = launch_session->rtsp_cipher ? "rtspenc://"s : "rtsp://"s;
    launch_session->client_cert = std::move(client.certificate);
    launch_session->client_name = std::move(client.name);
    launch_session->client_authorization = std::move(client.authorization);

    // Generate the unique identifiers for this connection that we will send later during RTSP handshake
    unsigned char raw_payload[8];
    RAND_bytes(raw_payload, sizeof(raw_payload));
    launch_session->av_ping_payload = util::hex_vec(raw_payload);
    RAND_bytes((unsigned char *) &launch_session->control_connect_data, sizeof(launch_session->control_connect_data));

    launch_session->iv.resize(16);
    uint32_t prepend_iv = util::endian::big<uint32_t>((int) util::from_view(get_arg(args, "rikeyid")));
    auto prepend_iv_p = (uint8_t *) &prepend_iv;
    std::copy(prepend_iv_p, prepend_iv_p + sizeof(prepend_iv), std::begin(launch_session->iv));
    return launch_session;
  }

  template<class T>
  struct tunnel;

  /**
   * @brief HTTPS tunnel session used for encrypted client requests.
   */
  template<>
  struct tunnel<SunshineHTTPS> {
    static auto constexpr to_string = "HTTPS"sv;  ///< To string.
  };

  /**
   * @brief Plain HTTP server wrapper used for non-TLS endpoints.
   */
  template<>
  struct tunnel<SimpleWeb::HTTP> {
    static auto constexpr to_string = "NONE"sv;  ///< To string.
  };

  /**
   * @brief Write req details to the log.
   *
   * @param request HTTP request data from the client.
   */
  template<class T>
  void print_req(std::shared_ptr<typename SimpleWeb::ServerBase<T>::Request> request) {
    BOOST_LOG(debug) << "GameStream "sv << tunnel<T>::to_string << ' ' << request->method << ' ' << request->path;
  }

  /**
   * @brief Return a GameStream HTTP not-found response.
   *
   * @param response HTTP response object to populate.
   * @param request HTTP request data from the client.
   */
  template<class T>
  void not_found(std::shared_ptr<typename SimpleWeb::ServerBase<T>::Response> response, std::shared_ptr<typename SimpleWeb::ServerBase<T>::Request> request) {
    print_req<T>(request);

    pt::ptree tree;
    tree.put("root.<xmlattr>.status_code", 404);

    std::ostringstream data;

    pt::write_xml(data, tree);
    response->write(data.str());

    *response
      << "HTTP/1.1 404 NOT FOUND\r\n"
      << data.str();

    response->close_connection_after_response = true;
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

  /**
   * @brief Build the GameStream server-info response.
   *
   * @param response HTTP response object to populate.
   * @param request HTTP request data from the client.
   */
  template<class T>
  void serverinfo(std::shared_ptr<typename SimpleWeb::ServerBase<T>::Response> response, std::shared_ptr<typename SimpleWeb::ServerBase<T>::Request> request) {
    print_req<T>(request);

    int pair_status = 0;
    if constexpr (std::is_same_v<SunshineHTTPS, T>) {
      auto args = request->parse_query_string();
      auto clientID = args.find("uniqueid"s);

      if (clientID != std::end(args)) {
        pair_status = 1;
      }
    }

    auto local_endpoint = request->local_endpoint();

    pt::ptree tree;

    tree.put("root.<xmlattr>.status_code", 200);
    tree.put("root.hostname", config::nvhttp.sunshine_name);

    tree.put("root.appversion", VERSION);
    tree.put("root.GfeVersion", GFE_VERSION);
    tree.put("root.uniqueid", http::unique_id);
    tree.put("root.HttpsPort", net::map_port(PORT_HTTPS));
    tree.put("root.ExternalPort", net::map_port(PORT_HTTP));
    tree.put("root.MaxLumaPixelsHEVC", video::active_hevc_mode > 1 ? "1869449984" : "0");

    // Only include the MAC address for requests sent from paired clients over HTTPS.
    // For HTTP requests, use a placeholder MAC address that Moonlight knows to ignore.
    if constexpr (std::is_same_v<SunshineHTTPS, T>) {
      tree.put("root.mac", platf::get_mac_address(net::addr_to_normalized_string(local_endpoint.address())));
    } else {
      tree.put("root.mac", "00:00:00:00:00:00");
    }

    // Moonlight clients track LAN IPv6 addresses separately from LocalIP which is expected to
    // always be an IPv4 address. If we return that same IPv6 address here, it will clobber the
    // stored LAN IPv4 address. To avoid this, we need to return an IPv4 address in this field
    // when we get a request over IPv6.
    //
    // HACK: We should return the IPv4 address of local interface here, but we don't currently
    // have that implemented. For now, we will emulate the behavior of GFE+GS-IPv6-Forwarder,
    // which returns 127.0.0.1 as LocalIP for IPv6 connections. Moonlight clients with IPv6
    // support know to ignore this bogus address.
    if (local_endpoint.address().is_v6() && !local_endpoint.address().to_v6().is_v4_mapped()) {
      tree.put("root.LocalIP", "127.0.0.1");
    } else {
      tree.put("root.LocalIP", net::addr_to_normalized_string(local_endpoint.address()));
    }

    const uint32_t codec_mode_flags = get_codec_mode_flags();
    tree.put("root.ServerCodecModeSupport", codec_mode_flags);

    if (!config::nvhttp.external_ip.empty()) {
      tree.put("root.ExternalIP", config::nvhttp.external_ip);
    }

    const auto current_appid = rtsp_stream::has_sessions() ? desktop_app_id : 0;
    tree.put("root.PairStatus", pair_status);
    tree.put("root.currentgame", current_appid);
    tree.put("root.state", current_appid > 0 ? "SUNSHINE_SERVER_BUSY" : "SUNSHINE_SERVER_FREE");

    std::ostringstream data;

    pt::write_xml(data, tree);
    response->write(data.str());
    response->close_connection_after_response = true;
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

  /**
   * @brief Build the GameStream application list response.
   *
   * @param response HTTP response object to populate.
   * @param request HTTP request data from the client.
   */
  void applist(resp_https_t response, req_https_t request) {
    print_req<SunshineHTTPS>(request);

    pt::ptree tree;

    auto g = util::fail_guard([&]() {
      std::ostringstream data;

      pt::write_xml(data, tree);
      response->write(data.str());
      response->close_connection_after_response = true;
    });

    auto &apps = tree.add_child("root", pt::ptree {});

    apps.put("<xmlattr>.status_code", 200);

    pt::ptree app;
    app.put("IsHdrSupported"s, video::active_hevc_mode >= 3 ? 1 : 0);
    app.put("AppTitle"s, "Desktop");
    app.put("ID", desktop_app_id);
    apps.push_back(std::make_pair("App", std::move(app)));
  }

  /**
   * @brief Launch the requested application for a GameStream session.
   *
   * @param host_audio Host audio.
   * @param response HTTP response object to populate.
   * @param request HTTP request data from the client.
   */
  void launch(bool &host_audio, resp_https_t response, req_https_t request) {
    print_req<SunshineHTTPS>(request);

    pt::ptree tree;
    bool revert_display_configuration {false};
    auto g = util::fail_guard([&]() {
      std::ostringstream data;

      if (tree.empty()) {
        BOOST_LOG(error) << EMPTY_PROPERTY_TREE_ERROR_MSG;
      }

      pt::write_xml(data, tree);
      response->write(data.str());
      response->close_connection_after_response = true;

      if (revert_display_configuration) {
        display_device::revert_configuration();
      }
    });

    auto client = verified_stream_client(request);
    if (!client || !client->authorized()) {
      tree.put("root.gamesession", 0);
      tree.put("root.<xmlattr>.status_code", 401);
      return;
    }
    if (rtsp_stream::has_pending_session()) {
      tree.put("root.gamesession", 0);
      tree.put("root.<xmlattr>.status_code", 503);
      return;
    }

    auto args = request->parse_query_string();
    if (
      args.find("rikey"s) == std::end(args) ||
      args.find("rikeyid"s) == std::end(args) ||
      args.find("localAudioPlayMode"s) == std::end(args) ||
      args.find("appid"s) == std::end(args)
    ) {
      tree.put("root.resume", 0);
      tree.put("root.<xmlattr>.status_code", 400);
      tree.put("root.<xmlattr>.status_message", "Missing a required launch parameter");

      return;
    }

    if (get_arg(args, "appid") != std::to_string(desktop_app_id)) {
      tree.put("root.gamesession", 0);
      tree.put("root.<xmlattr>.status_code", 404);
      return;
    }

    if (rtsp_stream::has_sessions()) {
      tree.put("root.gamesession", 0);
      tree.put("root.<xmlattr>.status_code", 400);
      tree.put("root.<xmlattr>.status_message", "A desktop session is already running");
      return;
    }

    host_audio = util::from_view(get_arg(args, "localAudioPlayMode"));
    auto launch_session = make_launch_session(host_audio, args, std::move(*client));

    if (rtsp_stream::session_count() == 0) {
      // The display should be restored in case something fails as there are no other sessions.
      revert_display_configuration = true;

      // We want to prepare display only if there are no active sessions at
      // the moment. This should be done before probing encoders as it could
      // change the active displays.
      display_device::configure_display(config::video, *launch_session);

      // Probe encoders again before streaming to ensure our chosen
      // encoder matches the active GPU (which could have changed
      // due to hotplugging, driver crash, primary monitor change,
      // or any number of other factors).
      if (video::probe_encoders()) {
        tree.put("root.<xmlattr>.status_code", 503);
        tree.put("root.<xmlattr>.status_message", "Failed to initialize video capture/encoding. Is a display connected and turned on?");
        tree.put("root.gamesession", 0);

        return;
      }
    }

    auto encryption_mode = net::encryption_mode_for_address(request->remote_endpoint().address());
    if (!launch_session->rtsp_cipher && encryption_mode == config::ENCRYPTION_MODE_MANDATORY) {
      BOOST_LOG(error) << "Rejecting client that cannot comply with mandatory encryption requirement"sv;

      tree.put("root.<xmlattr>.status_code", 403);
      tree.put("root.<xmlattr>.status_message", "Encryption is mandatory for this host but unsupported by the client");
      tree.put("root.gamesession", 0);

      return;
    }

    if (!rtsp_stream::launch_session_raise(launch_session)) {
      tree.put("root.gamesession", 0);
      tree.put("root.<xmlattr>.status_code", launch_session->authorized() ? 503 : 401);
      return;
    }
    tree.put("root.<xmlattr>.status_code", 200);
    tree.put(
      "root.sessionUrl0",
      std::format(
        "{}{}:{}",
        launch_session->rtsp_url_scheme,
        net::addr_to_url_escaped_string(request->local_endpoint().address()),
        static_cast<int>(net::map_port(rtsp_stream::RTSP_SETUP_PORT))
      )
    );
    tree.put("root.gamesession", 1);

    // Stream was started successfully, we will revert the config when the app or session terminates
    revert_display_configuration = false;
  }

  /**
   * @brief Resume an existing GameStream session.
   *
   * @param host_audio Host audio.
   * @param response HTTP response object to populate.
   * @param request HTTP request data from the client.
   */
  void resume(bool &host_audio, resp_https_t response, req_https_t request) {
    print_req<SunshineHTTPS>(request);

    pt::ptree tree;
    auto g = util::fail_guard([&]() {
      std::ostringstream data;

      if (tree.empty()) {
        BOOST_LOG(error) << EMPTY_PROPERTY_TREE_ERROR_MSG;
      }

      pt::write_xml(data, tree);
      response->write(data.str());
      response->close_connection_after_response = true;
    });

    auto client = verified_stream_client(request);
    if (!client || !client->authorized()) {
      tree.put("root.resume", 0);
      tree.put("root.<xmlattr>.status_code", 401);
      return;
    }
    if (rtsp_stream::has_pending_session()) {
      tree.put("root.resume", 0);
      tree.put("root.<xmlattr>.status_code", 503);
      return;
    }

    auto args = request->parse_query_string();
    if (
      args.find("rikey"s) == std::end(args) ||
      args.find("rikeyid"s) == std::end(args)
    ) {
      tree.put("root.resume", 0);
      tree.put("root.<xmlattr>.status_code", 400);
      tree.put("root.<xmlattr>.status_message", "Missing a required resume parameter");

      return;
    }

    // Newer Moonlight clients send localAudioPlayMode on /resume too,
    // so we should use it if it's present in the args and there are
    // no active sessions we could be interfering with.
    const bool no_active_sessions {rtsp_stream::session_count() == 0};
    if (no_active_sessions && args.find("localAudioPlayMode"s) != std::end(args)) {
      host_audio = util::from_view(get_arg(args, "localAudioPlayMode"));
    }
    const auto launch_session = make_launch_session(host_audio, args, std::move(*client));

    if (no_active_sessions) {
      // We want to prepare display only if there are no active sessions at
      // the moment. This should be done before probing encoders as it could
      // change the active displays.
      display_device::configure_display(config::video, *launch_session);

      // Probe encoders again before streaming to ensure our chosen
      // encoder matches the active GPU (which could have changed
      // due to hotplugging, driver crash, primary monitor change,
      // or any number of other factors).
      if (video::probe_encoders()) {
        tree.put("root.resume", 0);
        tree.put("root.<xmlattr>.status_code", 503);
        tree.put("root.<xmlattr>.status_message", "Failed to initialize video capture/encoding. Is a display connected and turned on?");

        return;
      }
    }

    auto encryption_mode = net::encryption_mode_for_address(request->remote_endpoint().address());
    if (!launch_session->rtsp_cipher && encryption_mode == config::ENCRYPTION_MODE_MANDATORY) {
      BOOST_LOG(error) << "Rejecting client that cannot comply with mandatory encryption requirement"sv;

      tree.put("root.<xmlattr>.status_code", 403);
      tree.put("root.<xmlattr>.status_message", "Encryption is mandatory for this host but unsupported by the client");
      tree.put("root.gamesession", 0);

      return;
    }

    if (!rtsp_stream::launch_session_raise(launch_session)) {
      if (no_active_sessions) {
        display_device::revert_configuration();
      }
      tree.put("root.resume", 0);
      tree.put("root.<xmlattr>.status_code", launch_session->authorized() ? 503 : 401);
      return;
    }
    tree.put("root.<xmlattr>.status_code", 200);
    tree.put(
      "root.sessionUrl0",
      std::format(
        "{}{}:{}",
        launch_session->rtsp_url_scheme,
        net::addr_to_url_escaped_string(request->local_endpoint().address()),
        static_cast<int>(net::map_port(rtsp_stream::RTSP_SETUP_PORT))
      )
    );
    tree.put("root.resume", 1);
  }

  /**
   * @brief Cancel streams owned by the authenticated caller.
   *
   * @param response HTTP response object to populate.
   * @param request HTTP request data from the client.
   */
  void cancel(resp_https_t response, req_https_t request) {
    print_req<SunshineHTTPS>(request);

    pt::ptree tree;
    auto g = util::fail_guard([&]() {
      std::ostringstream data;

      pt::write_xml(data, tree);
      response->write(data.str());
      response->close_connection_after_response = true;
    });

    const auto client = verified_stream_client(request);
    if (!client) {
      tree.put("root.cancel", 0);
      tree.put("root.<xmlattr>.status_code", 401);
      return;
    }

    const auto stopped = rtsp_stream::terminate_sessions_by_cert(client->certificate);
    if (stopped && !rtsp_stream::has_sessions()) {
      display_device::revert_configuration();
    }

    tree.put("root.cancel", 1);
    tree.put("root.<xmlattr>.status_code", 200);
  }

  /**
   * @brief Return an application asset requested by the client.
   *
   * @param response HTTP response object to populate.
   * @param request HTTP request data from the client.
   */
  void appasset(resp_https_t response, req_https_t request) {
    print_req<SunshineHTTPS>(request);

    auto args = request->parse_query_string();
    if (get_arg(args, "appid", "") != std::to_string(desktop_app_id)) {
      response->write(SimpleWeb::StatusCode::client_error_not_found);
      response->close_connection_after_response = true;
      return;
    }

    std::ifstream in(SUNSHINE_ASSETS_DIR "/desktop.png", std::ios::binary);
    SimpleWeb::CaseInsensitiveMultimap headers;
    headers.emplace("Content-Type", "image/png");
    response->write(SimpleWeb::StatusCode::success_ok, in, headers);
    response->close_connection_after_response = true;
  }

  void start() {
    platf::set_thread_name("nvhttp");
    auto shutdown_event = mail::man->event<bool>(mail::shutdown);

    auto port_http = net::map_port(PORT_HTTP);
    auto port_https = net::map_port(PORT_HTTPS);
    auto address_family = net::af_from_enum_string(config::sunshine.address_family);

    // resume doesn't always get the parameter "localAudioPlayMode"
    // launch will store it in host_audio
    bool host_audio {};

    https_server_t https_server {config::nvhttp.cert, config::nvhttp.pkey};
    http_server_t http_server;

    // Verify certificates after establishing connection
    https_server.verify = [](SSL *ssl) {
      return verified_stream_client(ssl).has_value();
    };

    https_server.on_verify_failed = [](resp_https_t resp, req_https_t req) {
      pt::ptree tree;
      auto g = util::fail_guard([&]() {
        std::ostringstream data;

        pt::write_xml(data, tree);
        resp->write(data.str());
        resp->close_connection_after_response = true;
      });

      tree.put("root.<xmlattr>.status_code"s, 401);
      tree.put("root.<xmlattr>.query"s, req->path);
      tree.put("root.<xmlattr>.status_message"s, "The client is not authorized. Certificate verification failed."s);
    };

    https_server.default_resource["GET"] = not_found<SunshineHTTPS>;
    https_server.resource["^/serverinfo$"]["GET"] = serverinfo<SunshineHTTPS>;
    https_server.resource["^/applist$"]["GET"] = applist;
    https_server.resource["^/appasset$"]["GET"] = appasset;
    https_server.resource["^/launch$"]["GET"] = [&host_audio](auto resp, auto req) {
      launch(host_audio, resp, req);
    };
    https_server.resource["^/resume$"]["GET"] = [&host_audio](auto resp, auto req) {
      resume(host_audio, resp, req);
    };
    https_server.resource["^/cancel$"]["GET"] = cancel;

    https_server.config.reuse_address = true;
    https_server.config.address = net::get_bind_address(address_family);
    https_server.config.port = port_https;

    http_server.default_resource["GET"] = not_found<SimpleWeb::HTTP>;
    http_server.resource["^/serverinfo$"]["GET"] = serverinfo<SimpleWeb::HTTP>;
    http_server.config.reuse_address = true;
    http_server.config.address = net::get_bind_address(address_family);
    http_server.config.port = port_http;

    auto accept_and_run = [&](auto *http_server) {
      try {
        std::string name = "nvhttp::" + std::to_string(http_server->config.port);
        platf::set_thread_name(name);
        http_server->start();
      } catch (boost::system::system_error &err) {
        // It's possible the exception gets thrown after calling http_server->stop() from a different thread
        if (shutdown_event->peek()) {
          return;
        }

        BOOST_LOG(fatal) << "Couldn't start http server on ports ["sv << port_https << ", "sv << port_https << "]: "sv << err.what();
        shutdown_event->raise(true);
        return;
      }
    };
    std::jthread ssl {accept_and_run, &https_server};
    std::jthread tcp {accept_and_run, &http_server};

    // Wait for any event
    shutdown_event->view();

    https_server.stop();
    http_server.stop();

    ssl.join();
    tcp.join();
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
