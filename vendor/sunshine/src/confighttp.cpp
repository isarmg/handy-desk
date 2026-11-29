/**
 * @file src/confighttp.cpp
 * @brief Private HTTPS administration API for the XSCC-managed Sunshine host.
 */
#include "confighttp.h"

#include <algorithm>
#include <chrono>
#include <cstdint>
#include <map>
#include <mutex>
#include <sstream>
#include <string>
#include <string_view>
#include <thread>

#include <boost/algorithm/string.hpp>
#include <nlohmann/json.hpp>
#include <Simple-Web-Server/crypto.hpp>

#include "config.h"
#include "crypto.h"
#include "display_device.h"
#include "globals.h"
#include "logging.h"
#include "network.h"
#include "nvhttp.h"
#include "platform/common.h"
#include "rtsp.h"
#include "utility.h"

using namespace std::literals;

namespace confighttp {
  namespace {
    using resp_https_t = std::shared_ptr<https_server_t::Response>;
    using req_https_t = std::shared_ptr<https_server_t::Request>;

    // CSRF token management
    /**
     * @brief CSRF token value and its expiration deadline.
     */
    struct csrf_token_t {
      std::string token;  ///< Random token value that must be echoed by the client.
      std::chrono::steady_clock::time_point expiration;  ///< Monotonic deadline after which the token is rejected.
    };

    std::map<std::string, csrf_token_t, std::less<>> csrf_tokens;  ///< CSRF tokens by client identifier. NOSONAR(cpp:S5421) - intentionally mutable global
    std::mutex csrf_tokens_mutex;  ///< Mutex protecting CSRF token storage. NOSONAR(cpp:S5421) - intentionally mutable global

    // CSRF token configuration
    /**
     * @brief Number of random bytes used when generating a CSRF token.
     */
    constexpr auto CSRF_TOKEN_SIZE = 32;  // 32 bytes = 256 bits
    /**
     * @brief Amount of time a generated CSRF token remains valid.
     */
    constexpr auto CSRF_TOKEN_LIFETIME = std::chrono::hours(1);  // Tokens valid for 1 hour

    /**
     * @brief Log the request details.
     * @param request The HTTP request object.
     */
    void print_req(const req_https_t &request) {
      BOOST_LOG(debug) << "METHOD :: "sv << request->method;
      BOOST_LOG(debug) << "DESTINATION :: "sv << request->path;

      for (auto &[name, val] : request->header) {
        const bool sensitive = SimpleWeb::case_insensitive_equal(name, "Authorization") ||
                               SimpleWeb::case_insensitive_equal(name, "Cookie") ||
                               SimpleWeb::case_insensitive_equal(name, "X-CSRF-Token");
        BOOST_LOG(debug) << name << " -- " << (sensitive ? "CREDENTIALS REDACTED" : val);
      }

      BOOST_LOG(debug) << " [--] "sv;

      for (auto &[name, val] : request->parse_query_string()) {
        BOOST_LOG(debug) << name << " -- " << (SimpleWeb::case_insensitive_equal(name, "csrf_token") ? "CREDENTIALS REDACTED" : val);
      }

      BOOST_LOG(debug) << " [--] "sv;
    }

    /**
     * @brief Send a response.
     * @param response The HTTP response object.
     * @param output_tree The JSON tree to send.
     */
    void send_response(const resp_https_t &response, const nlohmann::json &output_tree) {
      SimpleWeb::CaseInsensitiveMultimap headers;
      headers.emplace("Content-Type", "application/json");
      headers.emplace("X-Frame-Options", "DENY");
      headers.emplace("Content-Security-Policy", "frame-ancestors 'none';");
      response->write(output_tree.dump(), headers);
    }

    /**
     * @brief Send a 401 Unauthorized response.
     * @param response The HTTP response object.
     * @param request The HTTP request object.
     */
    void send_unauthorized(const resp_https_t &response, const req_https_t &request) {
      auto address = net::addr_to_normalized_string(request->remote_endpoint().address());
      BOOST_LOG(info) << "XSCC admin: ["sv << address << "] -- not authorized"sv;

      constexpr auto code = SimpleWeb::StatusCode::client_error_unauthorized;

      nlohmann::json tree;
      tree["status_code"] = code;
      tree["status"] = false;
      tree["error"] = "Unauthorized";

      const SimpleWeb::CaseInsensitiveMultimap headers {
        {"Content-Type", "application/json"},
        {"WWW-Authenticate", R"(Basic realm="Sunshine Gamestream Host", charset="UTF-8")"},
        {"X-Frame-Options", "DENY"},
        {"Content-Security-Policy", "frame-ancestors 'none';"}
      };

      response->write(code, tree.dump(), headers);
    }

    /**
     * @brief Authenticate the user.
     * @param response The HTTP response object.
     * @param request The HTTP request object.
     * @return True if the user is authenticated, false otherwise.
     */
    bool authenticate(const resp_https_t &response, const req_https_t &request) {
      const auto address = net::normalize_address(request->remote_endpoint().address());
      if (!address.is_loopback()) {
        BOOST_LOG(info) << "XSCC admin: ["sv << address << "] -- denied"sv;
        response->write(SimpleWeb::StatusCode::client_error_forbidden);
        return false;
      }

      // Managed admin credentials must be provisioned before serving requests.
      if (config::sunshine.username.empty()) {
        send_unauthorized(response, request);
        return false;
      }

      auto fg = util::fail_guard([&]() {
        send_unauthorized(response, request);
      });

      const auto auth = request->header.find("authorization");
      if (auth == request->header.end()) {
        return false;
      }

      const auto &rawAuth = auth->second;
      constexpr auto scheme = "Basic "sv;
      if (!boost::istarts_with(rawAuth, scheme)) {
        return false;
      }
      const auto authData = SimpleWeb::Crypto::Base64::decode(rawAuth.substr(scheme.size()));

      const auto index = authData.find(':');
      if (index == std::string::npos || index == authData.size() - 1) {
        return false;
      }

      const auto username = authData.substr(0, index);
      const auto password = authData.substr(index + 1);

      if (const auto hash = util::hex(crypto::hash(password + config::sunshine.salt)).to_string(); !boost::iequals(username, config::sunshine.username) || hash != config::sunshine.password) {
        return false;
      }

      fg.disable();
      return true;
    }

    /**
     * @brief Send a 404 Not Found response.
     * @param response The HTTP response object.
     */
    void not_found(const resp_https_t &response, const req_https_t &) {
      constexpr auto code = SimpleWeb::StatusCode::client_error_not_found;

      nlohmann::json tree;
      tree["status_code"] = code;
      tree["error"] = "Not Found";

      SimpleWeb::CaseInsensitiveMultimap headers;
      headers.emplace("Content-Type", "application/json");
      headers.emplace("X-Frame-Options", "DENY");
      headers.emplace("Content-Security-Policy", "frame-ancestors 'none';");

      response->write(code, tree.dump(), headers);
    }

    /**
     * @brief Send a 400 Bad Request response.
     * @param response The HTTP response object.
     * @param error_message The error message to include in the response.
     */
    void bad_request(const resp_https_t &response, const std::string &error_message) {
      constexpr auto code = SimpleWeb::StatusCode::client_error_bad_request;

      nlohmann::json tree;
      tree["status_code"] = code;
      tree["status"] = false;
      tree["error"] = error_message;

      SimpleWeb::CaseInsensitiveMultimap headers;
      headers.emplace("Content-Type", "application/json");
      headers.emplace("X-Frame-Options", "DENY");
      headers.emplace("Content-Security-Policy", "frame-ancestors 'none';");

      response->write(code, tree.dump(), headers);
    }

    /**
     * @brief Validate the request content type and send a bad request when mismatched.
     */
    bool check_content_type(const resp_https_t &response, const req_https_t &request, const std::string_view &contentType) {
      const auto requestContentType = request->header.find("content-type");
      if (requestContentType == request->header.end()) {
        bad_request(response, "Content type not provided");
        return false;
      }
      // Extract the media type part before any parameters (e.g., charset)
      std::string actualContentType = requestContentType->second;
      if (const size_t semicolonPos = actualContentType.find(';'); semicolonPos != std::string::npos) {
        actualContentType = actualContentType.substr(0, semicolonPos);
      }

      // Trim whitespace and convert to lowercase for case-insensitive comparison
      boost::algorithm::trim(actualContentType);
      boost::algorithm::to_lower(actualContentType);

      std::string expectedContentType(contentType);
      boost::algorithm::to_lower(expectedContentType);

      if (actualContentType != expectedContentType) {
        bad_request(response, "Content type mismatch");
        return false;
      }
      return true;
    }

    /**
     * @brief Get a unique client identifier for CSRF token management.
     * @param request The HTTP request object.
     * @return A unique identifier based on username or IP address.
     */
    std::string get_client_id(const req_https_t &request) {
      // Try to use the authenticated username as client ID
      if (const auto auth = request->header.find("authorization"); !config::sunshine.username.empty() && auth != request->header.end()) {
        if (const auto &rawAuth = auth->second; rawAuth.rfind("Basic "sv, 0) == 0) {
          auto authData = SimpleWeb::Crypto::Base64::decode(rawAuth.substr("Basic "sv.length()));
          if (const auto index = static_cast<int>(authData.find(':')); index < authData.size() - 1) {
            return authData.substr(0, index);  // Return username
          }
        }
      }

      // Fall back to IP address if no username
      return net::addr_to_normalized_string(request->remote_endpoint().address());
    }

    /**
     * @brief Generate a new CSRF token for a client.
     * @param client_id A unique identifier for the client (e.g., session ID or username).
     * @return The generated CSRF token.
     */
    std::string generate_csrf_token(const std::string &client_id) {
      // Generate a cryptographically secure random token
      std::string token = crypto::rand_alphabet(CSRF_TOKEN_SIZE);

      std::scoped_lock lock(csrf_tokens_mutex);

      // Clean up expired tokens first
      const auto now = std::chrono::steady_clock::now();
      std::erase_if(csrf_tokens, [&now](const auto &entry) {
        return entry.second.expiration < now;
      });

      // Store the token with expiration
      csrf_tokens[client_id] = csrf_token_t {
        token,
        now + CSRF_TOKEN_LIFETIME
      };

      return token;
    }

    /**
     * @brief Validate a stored CSRF token for a client against a provided token string.
     * @param response The HTTP response object.
     * @param request The HTTP request object.
     * @param client_id A unique identifier for the client.
     * @param provided_token The token string to validate.
     * @return True if the token is valid, false otherwise.
     */
    bool validate_stored_csrf_token(const resp_https_t &response, const req_https_t &request, const std::string_view client_id, const std::string_view provided_token) {
      std::scoped_lock lock(csrf_tokens_mutex);
      const auto token_it = csrf_tokens.find(client_id);

      if (token_it == csrf_tokens.end()) {
        auto address = net::addr_to_normalized_string(request->remote_endpoint().address());
        BOOST_LOG(error) << "XSCC admin: ["sv << address << "] -- CSRF token validation failed: no token found for client"sv;
        bad_request(response, "Invalid CSRF token");
        return false;
      }

      if (const auto now = std::chrono::steady_clock::now(); token_it->second.expiration < now) {
        csrf_tokens.erase(token_it);
        auto address = net::addr_to_normalized_string(request->remote_endpoint().address());
        BOOST_LOG(error) << "XSCC admin: ["sv << address << "] -- CSRF token validation failed: token expired"sv;
        bad_request(response, "CSRF token expired");
        return false;
      }

      if (token_it->second.token != provided_token) {
        auto address = net::addr_to_normalized_string(request->remote_endpoint().address());
        BOOST_LOG(error) << "XSCC admin: ["sv << address << "] -- CSRF token validation failed: token mismatch"sv;
        bad_request(response, "Invalid CSRF token");
        return false;
      }

      return true;
    }

    /**
     * @brief Validate CSRF token.
     */
    bool validate_csrf_token(const resp_https_t &response, const req_https_t &request, const std::string &client_id) {
      // Helper function to check if a URL starts with any allowed origin
      auto is_allowed_origin = [](const std::string_view url) {
        return std::ranges::any_of(config::sunshine.csrf_allowed_origins, [&url](const std::string &allowed_origin) {
          // Ensure exact prefix match (with ":" or "/" after to prevent malicious.com matching allowed.com)
          if (url.rfind(allowed_origin, 0) != 0) {  // rfind with pos=0 checks if the url starts with allowed_origin
            return false;
          }
          // Check that it's followed by ":" (port) or "/" (path) or is an exact match
          const size_t len = allowed_origin.length();
          return url.length() == len || url[len] == ':' || url[len] == '/';
        });
      };

      // Check if the request is from the same origin (Origin or Referer header matches configured allowed origins)
      const auto origin_it = request->header.find("Origin");
      if (origin_it != request->header.end() && is_allowed_origin(origin_it->second)) {
        // Same origin request - allow without CSRF token
        return true;
      }

      // If we have a Referer header, check if it's same-origin
      const auto referer_it = request->header.find("Referer");
      if (referer_it != request->header.end() && is_allowed_origin(referer_it->second)) {
        // Same origin request - allow without CSRF token
        return true;
      }

      // If neither Origin nor Referer is present, this cannot be a browser-initiated CSRF attack.
      // Non-browser clients (e.g. curl, scripts) never send these headers, and a malicious web page
      // cannot cause a non-browser client to make requests on a user's behalf.
      if (origin_it == request->header.end() && referer_it == request->header.end()) {
        return true;
      }

      // A browser-like request arrived with an Origin/Referer that doesn't match an allowed origin.
      // Require a CSRF token.
      const std::string_view blocked_origin = (origin_it != request->header.end()) ? origin_it->second : referer_it->second;
      // Extract token from X-CSRF-Token header
      const auto header_it = request->header.find("X-CSRF-Token");
      if (header_it == request->header.end()) {
        // Also check query parameters as fallback
        auto query_params = request->parse_query_string();
        const auto query_it = query_params.find("csrf_token");
        if (query_it == query_params.end()) {
          auto address = net::addr_to_normalized_string(request->remote_endpoint().address());
          BOOST_LOG(error) << "XSCC admin: ["sv << address << "] -- CSRF protection blocked request from origin: "sv << blocked_origin;
          bad_request(response, "Missing CSRF token");
          return false;
        }

        return validate_stored_csrf_token(response, request, client_id, query_it->second);
      }

      // Validate token from header
      return validate_stored_csrf_token(response, request, client_id, header_it->second);
    }

    /**
     * @brief Get a CSRF token for the authenticated user.
     * @param response The HTTP response object.
     * @param request The HTTP request object.
     *
     * @api_examples{/api/csrf-token| GET| null}
     */
    void getCSRFToken(const resp_https_t &response, const req_https_t &request) {
      if (!authenticate(response, request)) {
        return;
      }

      print_req(request);

      std::string client_id = get_client_id(request);
      std::string token = generate_csrf_token(client_id);

      nlohmann::json output_tree;
      output_tree["csrf_token"] = token;
      send_response(response, output_tree);
    }

    /**
     * @brief Get the list of paired clients.
     * @param response The HTTP response object.
     * @param request The HTTP request object.
     *
     * @api_examples{/api/clients/list| GET| null}
     */
    void getClients(const resp_https_t &response, const req_https_t &request) {
      if (!authenticate(response, request)) {
        return;
      }

      print_req(request);

      const nlohmann::json named_certs = nvhttp::get_all_clients();

      nlohmann::json output_tree;
      output_tree["named_certs"] = named_certs;
      output_tree["status"] = true;
      send_response(response, output_tree);
    }

    void stop_client_streams(const std::string_view uuid) {
      const auto cert = nvhttp::get_cert_by_uuid(uuid);
      if (!cert.empty() && rtsp_stream::terminate_sessions_by_cert(cert) && !rtsp_stream::has_sessions()) {
        display_device::revert_configuration();
      }
    }

    /**
     * @brief Disable a paired client.
     * @param response The HTTP response object.
     * @param request The HTTP request object.
     * The body for the POST request should be JSON serialized in the following format:
     * @code{.json}
     * {
     *   "uuid": "<uuid>",
     *   "enabled": false
     * }
     * @endcode
     *
     * @api_examples{/api/clients/update| POST| {"uuid":"<uuid>","enabled":false}}
     */
    void disableClient(const resp_https_t &response, const req_https_t &request) {
      if (!check_content_type(response, request, "application/json")) {
        return;
      }
      if (!authenticate(response, request)) {
        return;
      }
      std::string client_id = get_client_id(request);
      if (!validate_csrf_token(response, request, client_id)) {
        return;
      }

      print_req(request);

      std::stringstream ss;
      ss << request->content.rdbuf();
      try {
        const auto body = nlohmann::json::parse(ss.str());
        const auto &client = body.at("uuid");
        const auto &enabled = body.at("enabled");
        if (!client.is_string() || !enabled.is_boolean() || enabled.get<bool>()) {
          bad_request(response, "Expected a client UUID and enabled set to false");
          return;
        }

        const auto &uuid = client.get_ref<const std::string &>();
        const bool disabled = nvhttp::set_client_enabled(uuid, false);
        if (disabled) {
          stop_client_streams(uuid);
        }

        send_response(response, nlohmann::json {{"status", disabled}});
      } catch (const nlohmann::json::exception &) {
        bad_request(response, "Invalid client disable request");
      }
    }

    /**
     * @brief Update the managed stream lease for one paired client.
     *
     * @api_examples{/api/xscc/lease| POST| {"uuid":"<uuid>","lease_ms":5000}}
     */
    void setXsccLease(const resp_https_t &response, const req_https_t &request) {
      if (!check_content_type(response, request, "application/json") ||
          !authenticate(response, request) ||
          !validate_csrf_token(response, request, get_client_id(request))) {
        return;
      }

      try {
        const auto body = nlohmann::json::parse(request->content);
        const auto &uuid = body.at("uuid");
        const auto &lease = body.at("lease_ms");
        if (!uuid.is_string() || !lease.is_number_integer() ||
            lease.get<std::uint64_t>() > static_cast<std::uint64_t>(nvhttp::MAX_XSCC_LEASE.count())) {
          bad_request(response, "Expected a client UUID and an integer lease_ms from 0 to 5000");
          return;
        }

        const auto &client = uuid.get_ref<const std::string &>();
        const auto lifetime = std::chrono::milliseconds {lease.get<std::int64_t>()};
        const bool updated = nvhttp::set_stream_lease(client, lifetime);
        if (updated && lifetime == std::chrono::milliseconds::zero()) {
          stop_client_streams(client);
        }
        send_response(response, nlohmann::json {{"status", updated}});
      } catch (const nlohmann::json::exception &) {
        bad_request(response, "Invalid XSCC stream lease");
      }
    }

    /**
     * @brief Get the effective streaming prerequisites checked by XSCC.
     * @param response The HTTP response object.
     * @param request The HTTP request object.
     *
     * @api_examples{/api/config| GET| null}
     */
    void getConfig(const resp_https_t &response, const req_https_t &request) {
      if (!authenticate(response, request)) {
        return;
      }

      print_req(request);

      const nlohmann::json prerequisites {
        {"status", true},
        {"version", PROJECT_VERSION},
        {"origin_web_ui_allowed", "pc"},
        {"lan_encryption_mode", std::to_string(config::stream.lan_encryption_mode)},
        {"wan_encryption_mode", std::to_string(config::stream.wan_encryption_mode)},
        {"upnp", "disabled"}
      };
      send_response(response, prerequisites);
    }

    /**
     * @brief List client pairing requests that are waiting for PIN approval.
     *
     * @api_examples{/api/pin| GET| null}
     */
    void getPendingPairings(const resp_https_t &response, const req_https_t &request) {
      if (!authenticate(response, request)) {
        return;
      }

      print_req(request);

      nlohmann::json output_tree;
      output_tree["pairings"] = nlohmann::json::array();
      for (const auto &pairing : nvhttp::get_pending_pairings()) {
        output_tree["pairings"].push_back({
          {"id", pairing.id},
          {"name", pairing.name},
          {"address", pairing.address},
          {"certificate_sha256", pairing.certificate_sha256},
        });
      }
      send_response(response, output_tree);
    }

    /**
     * @brief Submit a PIN and return whether the selected client completes pairing.
     *
     * The request remains open for up to the configured `ping_timeout` while
     * Moonlight completes the cryptographic handshake. A wrong PIN, protocol
     * failure, cancellation, or timeout returns `{"status":false}`.
     * The body for the post request should be JSON serialized in the following format:
     * @code{.json}
     * {
     *   "pairing_id": "<pairing_id>",
     *   "certificate_sha256": "<lowercase sha256 of the client certificate DER>",
     *   "pin": "<pin>",
     *   "name": "Friendly Client Name"
     * }
     * @endcode
     *
     * @api_examples{/api/pin| POST| {"pairing_id":"0123456789abcdef0123456789abcdef","certificate_sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","pin":"1234","name":"My PC"}}
     */
    void savePin(const resp_https_t &response, const req_https_t &request) {
      if (!check_content_type(response, request, "application/json")) {
        return;
      }
      if (!authenticate(response, request)) {
        return;
      }

      std::string client_id = get_client_id(request);
      if (!validate_csrf_token(response, request, client_id)) {
        return;
      }

      print_req(request);

      std::stringstream ss;
      ss << request->content.rdbuf();
      try {
        nlohmann::json output_tree;
        nlohmann::json input_tree = nlohmann::json::parse(ss);
        const std::string name = input_tree.value("name", "");
        const std::string pairing_id = input_tree.value("pairing_id", "");
        const std::string digest = input_tree.value("certificate_sha256", "");
        const std::string pin = input_tree.value("pin", "");
        if (!nvhttp::is_valid_pairing_id(pairing_id)) {
          bad_request(response, "pairing_id must contain exactly 32 hexadecimal characters");
          return;
        }
        if (!nvhttp::is_valid_certificate_sha256(digest)) {
          bad_request(response, "certificate_sha256 must contain exactly 64 lowercase hexadecimal characters");
          return;
        }
        if (!nvhttp::is_valid_pairing_pin(pin)) {
          bad_request(response, "PIN must contain exactly 4 numeric digits");
          return;
        }
        if (!nvhttp::is_valid_pairing_name(name)) {
          bad_request(response, "Client name must contain between 1 and 128 bytes");
          return;
        }

        output_tree["status"] = nvhttp::pin(pairing_id, digest, pin, name);
        send_response(response, output_tree);
      } catch (const nlohmann::json::exception &) {
        bad_request(response, "Invalid pairing approval");
      }
    }
  }  // namespace

  void configure_xscc_admin(https_server_t &server) {
    server.config.address = "127.0.0.1";

    for (const auto method : {"CONNECT", "DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT", "TRACE"}) {
      server.default_resource[method] = not_found;
    }

    server.resource["^/api/clients/list$"]["GET"] = getClients;
    server.resource["^/api/clients/update$"]["POST"] = disableClient;
    server.resource["^/api/config$"]["GET"] = getConfig;
    server.resource["^/api/csrf-token$"]["GET"] = getCSRFToken;
    server.resource["^/api/pin$"]["GET"] = getPendingPairings;
    server.resource["^/api/pin$"]["POST"] = savePin;
    server.resource["^/api/xscc/lease$"]["POST"] = setXsccLease;
  }

  /**
   * @brief Start the private XSCC administration server.
   */
  void start() {
    platf::set_thread_name("confighttp");
    const auto shutdown_event = mail::man->event<bool>(mail::shutdown);

    const auto port_https = net::map_port(PORT_HTTPS);
    https_server_t server {config::nvhttp.cert, config::nvhttp.pkey};
    configure_xscc_admin(server);
    server.config.reuse_address = true;
    server.config.port = port_https;

    auto accept_and_run = [&](auto *server) {
      try {
        platf::set_thread_name("confighttp::tcp");
        server->start([server](const unsigned short port) {
          BOOST_LOG(info) << "XSCC administration API listening at [https://"sv << server->config.address << ":" << port << "]";
        });
      } catch (boost::system::system_error &err) {
        // It's possible the exception gets thrown after calling server->stop() from a different thread
        if (shutdown_event->peek()) {
          return;
        }

        BOOST_LOG(fatal) << "Couldn't start the XSCC administration HTTPS server on port ["sv << port_https << "]: "sv << err.what();
        shutdown_event->raise(true);
        return;
      }
    };
    std::jthread tcp {accept_and_run, &server};

    // Wait for any event
    shutdown_event->view();

    server.stop();

    tcp.join();
  }
}  // namespace confighttp
