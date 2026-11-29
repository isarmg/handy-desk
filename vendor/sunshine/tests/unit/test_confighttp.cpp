/**
 * @file tests/unit/test_confighttp.cpp
 * @brief Exercise the private XSCC administration API over HTTPS.
 */
#include "../tests_common.h"

#include <array>
#include <chrono>
#include <exception>
#include <filesystem>
#include <format>
#include <fstream>
#include <future>
#include <memory>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#include <nlohmann/json.hpp>
#include <Simple-Web-Server/client_https.hpp>
#include <Simple-Web-Server/crypto.hpp>

#include <src/config.h>
#include <src/confighttp.h>
#include <src/crypto.h>
#include <src/nvhttp.h>
#include <src/utility.h>

namespace {
  // Test certificates
  const std::string TEST_PRIVATE_KEY = R"(-----BEGIN PRIVATE KEY-----
MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQDLePNlWN06FLlM
ujWzIX8UICO7SWfH5DXlafVjpxwi/WCkdO6FxixqRNGu71wMvJXFbDlNR8fqX2xo
+eq17J3uFKn+qdjmP3L38bkqxhoJ/nCrXkeGyCTQ+Daug63ZYSJeW2Mmf+LAR5/i
/fWYfXpSlbcf5XJQPEWvENpLqWu+NOU50dJXIEVYpUXRx2+x4ZbwkH7tVJm94L+C
OUyiJKQPyWgU2aFsyJGwHFfePfSUpfYHqbHZV/ILpY59VJairBwE99bx/mBvMI7a
hBmJTSDuDffJcPDhFF5kZa0UkQPrPvhXcQaSRti7v0VonEQj8pTSnGYr9ktWKk92
wxDyn9S3AgMBAAECggEAbEhQ14WELg2rUz7hpxPTaiV0fo4hEcrMN+u8sKzVF3Xa
QYsNCNoe9urq3/r39LtDxU3D7PGfXYYszmz50Jk8ruAGW8WN7XKkv3i/fxjv8JOc
6EYDMKJAnYkKqLLhCQddX/Oof2udg5BacVWPpvhX6a1NSEc2H6cDupfwZEWkVhMi
bCC3JcNmjFa8N7ow1/5VQiYVTjpxfV7GY1GRe7vMvBucdQKH3tUG5PYXKXytXw/j
KDLaECiYVT89KbApkI0zhy7I5g3LRq0Rs5fmYLCjVebbuAL1W5CJHFJeFOgMKvnO
QSl7MfHkTnzTzUqwkwXjgNMGsTosV4UloL9gXVF6GQKBgQD5fI771WETkpaKjWBe
6XUVSS98IOAPbTGpb8CIhSjzCuztNAJ+0ey1zklQHonMFbdmcWTkTJoF3ECqAos9
vxB4ROg+TdqGDcRrXa7Twtmhv66QvYxttkaK3CqoLX8CCTnjgXBCijo6sCpo6H1T
+y55bBDpxZjNFT5BV3+YPBfWQwKBgQDQyNt+saTqJqxGYV7zWQtOqKORRHAjaJpy
m5035pky5wORsaxQY8HxbsTIQp9jBSw3SQHLHN/NAXDl2k7VAw/axMc+lj9eW+3z
2Hv5LVgj37jnJYEpYwehvtR0B4jZnXLyLwShoBdRPkGlC5fs9+oWjQZoDwMLZfTg
eZVOJm6SfQKBgQDfxYcB/kuKIKsCLvhHaSJpKzF6JoqRi6FFlkScrsMh66TCxSmP
0n58O0Cqqhlyge/z5LVXyBVGOF2Pn6SAh4UgOr4MVAwyvNp2aprKuTQ2zhSnIjx4
k0sGdZ+VJOmMS/YuRwUHya+cwDHp0s3Gq77tja5F38PD/s/OD8sUIqJGvQKBgBfI
6ghy4GC0ayfRa+m5GSqq14dzDntaLU4lIDIAGS/NVYDBhunZk3yXq99Mh6/WJQVf
Uc77yRsnsN7ekeB+as33YONmZm2vd1oyLV1jpwjfMcdTZHV8jKAGh1l4ikSQRUoF
xTdMb5uXxg6xVWtvisFq63HrU+N2iAESmMnAYxRZAoGAVEFJRRjPrSIUTCCKRiTE
br+cHqy6S5iYRxGl9riKySBKeU16fqUACIvUqmqlx4Secj3/Hn/VzYEzkxcSPwGi
qMgdS0R+tacca7NopUYaaluneKYdS++DNlT/m+KVHqLynQr54z1qBlThg9KGrpmM
LGZkXtQpx6sX7v3Kq56PkNk=
-----END PRIVATE KEY-----)";

  const std::string TEST_PUBLIC_CERT = R"(-----BEGIN CERTIFICATE-----
MIIC6zCCAdOgAwIBAgIBATANBgkqhkiG9w0BAQsFADA5MQswCQYDVQQGEwJJVDEW
MBQGA1UECgwNR2FtZXNPbldoYWxlczESMBAGA1UEAwwJbG9jYWxob3N0MB4XDTIy
MDQwOTA5MTYwNVoXDTQyMDQwNDA5MTYwNVowOTELMAkGA1UEBhMCSVQxFjAUBgNV
BAoMDUdhbWVzT25XaGFsZXMxEjAQBgNVBAMMCWxvY2FsaG9zdDCCASIwDQYJKoZI
hvcNAQEBBQADggEPADCCAQoCggEBAMt482VY3ToUuUy6NbMhfxQgI7tJZ8fkNeVp
9WOnHCL9YKR07oXGLGpE0a7vXAy8lcVsOU1Hx+pfbGj56rXsne4Uqf6p2OY/cvfx
uSrGGgn+cKteR4bIJND4Nq6DrdlhIl5bYyZ/4sBHn+L99Zh9elKVtx/lclA8Ra8Q
2kupa7405TnR0lcgRVilRdHHb7HhlvCQfu1Umb3gv4I5TKIkpA/JaBTZoWzIkbAc
V9499JSl9gepsdlX8guljn1UlqKsHAT31vH+YG8wjtqEGYlNIO4N98lw8OEUXmRl
rRSRA+s++FdxBpJG2Lu/RWicRCPylNKcZiv2S1YqT3bDEPKf1LcCAwEAATANBgkq
hkiG9w0BAQsFAAOCAQEAqPBqzvDjl89pZMll3Ge8RS7HeDuzgocrhOcT2jnk4ag7
/TROZuISjDp6+SnL3gPEt7E2OcFAczTg3l/wbT5PFb6vM96saLm4EP0zmLfK1FnM
JDRahKutP9rx6RO5OHqsUB+b4jA4W0L9UnXUoLKbjig501AUix0p52FBxu+HJ90r
HlLs3Vo6nj4Z/PZXrzaz8dtQ/KJMpd/g/9xlo6BKAnRk5SI8KLhO4hW6zG0QA56j
X4wnh1bwdiidqpcgyuKossLOPxbS786WmsesaAWPnpoY6M8aija+ALwNNuWWmyMg
9SVDV76xJzM36Uq7Kg3QJYTlY04WmPIdJHkCtXWf9g==
-----END CERTIFICATE-----)";
  constexpr auto TEST_CERTIFICATE_SHA256 = "124548a2282f95a1f16fc98b713309f91806ffdc0100a8f760633171adc0161f";
}  // namespace

class ConfigHttpTest: public BaseTest {
protected:
  std::unique_ptr<confighttp::https_server_t> server;
  std::unique_ptr<SimpleWeb::Client<SimpleWeb::HTTPS>> client;
  std::jthread server_thread;
  unsigned short port = 0;

  std::string saved_username;
  std::string saved_password;
  std::string saved_salt;
  std::vector<std::string> saved_csrf_allowed_origins;
  std::filesystem::path certificates_dir;

  void SetUp() override {
    BaseTest::SetUp();
    nvhttp::expire_pair_sessions(std::chrono::steady_clock::time_point::max());

    saved_username = config::sunshine.username;
    saved_password = config::sunshine.password;
    saved_salt = config::sunshine.salt;
    saved_csrf_allowed_origins = config::sunshine.csrf_allowed_origins;

    config::sunshine.username = "testuser";
    config::sunshine.salt = "testsalt";
    config::sunshine.password = util::hex(crypto::hash("testpass" + config::sunshine.salt)).to_string();
    config::sunshine.csrf_allowed_origins = {"https://127.0.0.1"};

    certificates_dir = std::filesystem::temp_directory_path() / "sunshine_test_confighttp";
    std::filesystem::create_directories(certificates_dir);
    const auto cert_file = certificates_dir / "test_cert.pem";
    const auto key_file = certificates_dir / "test_key.pem";
    std::ofstream(cert_file) << TEST_PUBLIC_CERT;
    std::ofstream(key_file) << TEST_PRIVATE_KEY;

    server = std::make_unique<confighttp::https_server_t>(cert_file.string(), key_file.string());
    confighttp::configure_xscc_admin(*server);
    server->config.port = 0;

    std::promise<unsigned short> bound_port;
    auto ready = bound_port.get_future();
    server_thread = std::jthread([this, bound_port = std::move(bound_port)]() mutable {
      try {
        server->start([&bound_port](const unsigned short assigned_port) {
          bound_port.set_value(assigned_port);
        });
      } catch (...) {
        bound_port.set_exception(std::current_exception());
      }
    });
    port = ready.get();

    client = std::make_unique<SimpleWeb::Client<SimpleWeb::HTTPS>>(std::format("127.0.0.1:{}", port), false);
    client->config.timeout = 5;
  }

  void TearDown() override {
    if (server) {
      server->stop();
    }
    if (server_thread.joinable()) {
      server_thread.join();
    }

    config::sunshine.username = saved_username;
    config::sunshine.password = saved_password;
    config::sunshine.salt = saved_salt;
    config::sunshine.csrf_allowed_origins = saved_csrf_allowed_origins;
    nvhttp::expire_pair_sessions(std::chrono::steady_clock::time_point::max());
    std::filesystem::remove_all(certificates_dir);
    BaseTest::TearDown();
  }

  static std::string create_auth_header(const std::string &username, const std::string &password) {
    return "Basic " + SimpleWeb::Crypto::Base64::encode(username + ":" + password);
  }

  /**
   * @brief Insert a test pairing request into the production pending-session registry.
   *
   * @return Unguessable approval identifier assigned to the request.
   */
  static std::string insert_pending_pairing() {
    nvhttp::pair_session_t session;
    session.client.uniqueID = "rest-api-client";
    session.client.cert = TEST_PUBLIC_CERT;
    session.async_insert_pin.salt = "ff5dc6eda99339a8a0793e216c4257c4";
    session.async_insert_pin.device_name = "REST client";
    session.async_insert_pin.address = "192.0.2.30";

    std::string pairing_id;
    EXPECT_EQ(nvhttp::insert_pair_session(std::move(session), pairing_id), nvhttp::pair_session_insert_e::ADDED);
    return pairing_id;
  }

  static SimpleWeb::CaseInsensitiveMultimap authorized_json() {
    return {{"Content-Type", "application/json"}, {"Authorization", create_auth_header("testuser", "testpass")}};
  }
};

TEST_F(ConfigHttpTest, XsccAdminRoutesRequireBasicAuthentication) {
  EXPECT_EQ(server->config.address, "127.0.0.1");

  for (const auto path : {"/api/config", "/api/csrf-token", "/api/pin", "/api/clients/list"}) {
    SCOPED_TRACE(path);
    const auto response = client->request("GET", path);
    EXPECT_EQ(response->status_code, "401 Unauthorized");
    EXPECT_NE(response->header.find("WWW-Authenticate"), response->header.end());
  }

  const SimpleWeb::CaseInsensitiveMultimap headers {{"Content-Type", "application/json"}};
  for (const auto path : {"/api/pin", "/api/clients/update", "/api/xscc/lease"}) {
    SCOPED_TRACE(path);
    EXPECT_EQ(client->request("POST", path, "{}", headers)->status_code, "401 Unauthorized");
  }
}

TEST_F(ConfigHttpTest, XsccAdminReportsOnlyEffectivePrerequisites) {
  const SimpleWeb::CaseInsensitiveMultimap headers {{"Authorization", create_auth_header("testuser", "testpass")}};
  const auto response = client->request("GET", "/api/config", "", headers);
  ASSERT_EQ(response->status_code, "200 OK");
  const nlohmann::json expected {
    {"status", true},
    {"version", PROJECT_VERSION},
    {"origin_web_ui_allowed", "pc"},
    {"lan_encryption_mode", std::to_string(config::stream.lan_encryption_mode)},
    {"wan_encryption_mode", std::to_string(config::stream.wan_encryption_mode)},
    {"upnp", "disabled"}
  };
  EXPECT_EQ(nlohmann::json::parse(response->content.string()), expected);
}

TEST_F(ConfigHttpTest, XsccAdminRejectsMissingCredentialsWithoutRedirecting) {
  config::sunshine.username.clear();
  const auto response = client->request("GET", "/api/config");
  EXPECT_EQ(response->status_code, "401 Unauthorized");
  EXPECT_EQ(response->header.find("Location"), response->header.end());
}

TEST_F(ConfigHttpTest, XsccAdminReturnsNotFoundForRemovedRoutes) {
  const SimpleWeb::CaseInsensitiveMultimap headers {
    {"Authorization", create_auth_header("testuser", "testpass")},
    {"Content-Type", "application/json"}
  };
  for (const auto path : {"/", "/pin", "/config", "/welcome", "/images/sunshine.ico", "/assets/index.js", "/api/apps", "/api/browse", "/api/logs"}) {
    SCOPED_TRACE(path);
    EXPECT_EQ(client->request("GET", path, "", headers)->status_code, "404 Not Found");
  }
  for (const auto path : {"/api/apps", "/api/clients/unpair", "/api/config", "/api/password", "/api/restart"}) {
    SCOPED_TRACE(path);
    EXPECT_EQ(client->request("POST", path, "{}", headers)->status_code, "404 Not Found");
  }
  EXPECT_EQ(client->request("DELETE", "/api/pin", "{}", headers)->status_code, "404 Not Found");
  EXPECT_EQ(client->request("DELETE", "/api/apps/0", "{}", headers)->status_code, "404 Not Found");
}

TEST_F(ConfigHttpTest, XsccAdminClientUpdateOnlyAllowsDisable) {
  const SimpleWeb::CaseInsensitiveMultimap headers {
    {"Authorization", create_auth_header("testuser", "testpass")},
    {"Content-Type", "application/json"}
  };
  const auto uuid = "00000000-0000-0000-0000-000000000001";
  const auto enable = std::format(R"({{"uuid":"{}","enabled":true}})", uuid);
  EXPECT_EQ(client->request("POST", "/api/clients/update", enable, headers)->status_code, "400 Bad Request");

  const auto disable = std::format(R"({{"uuid":"{}","enabled":false}})", uuid);
  const auto response = client->request("POST", "/api/clients/update", disable, headers);
  ASSERT_EQ(response->status_code, "200 OK");
  EXPECT_FALSE(nlohmann::json::parse(response->content.string()).at("status").get<bool>());
}

TEST_F(ConfigHttpTest, XsccLeaseRequiresAuthenticatedRequestsAndBoundedIntegerLifetime) {
  const auto path = "/api/xscc/lease";
  const auto valid = R"({"uuid":"00000000-0000-0000-0000-000000000001","lease_ms":5000})";
  SimpleWeb::CaseInsensitiveMultimap headers;
  headers.emplace("Content-Type", "application/json");
  EXPECT_EQ(client->request("POST", path, valid, headers)->status_code, "401 Unauthorized");

  headers.emplace("Authorization", create_auth_header("testuser", "testpass"));
  headers.emplace("Origin", "https://example.invalid");
  EXPECT_EQ(client->request("POST", path, valid, headers)->status_code, "400 Bad Request");
  headers.erase("Origin");
  for (const auto duration : {"-1", "5001", "1.5", "true", "18446744073709551615"}) {
    const auto body = std::format(R"({{"uuid":"00000000-0000-0000-0000-000000000001","lease_ms":{}}})", duration);
    EXPECT_EQ(client->request("POST", path, body, headers)->status_code, "400 Bad Request");
  }

  const auto response = client->request("POST", path, valid, headers);
  ASSERT_EQ(response->status_code, "200 OK");
  EXPECT_FALSE(nlohmann::json::parse(response->content.string()).at("status").get<bool>());
}

TEST_F(ConfigHttpTest, PairingApprovalRejectsCrossOriginWithoutCsrfToken) {
  const std::string pairing_id = insert_pending_pairing();
  SimpleWeb::CaseInsensitiveMultimap headers;
  headers.emplace("Authorization", create_auth_header("testuser", "testpass"));
  headers.emplace("Content-Type", "application/json");
  headers.emplace("Origin", "https://example.invalid");

  const auto post_response = client->request(
    "POST",
    "/api/pin",
    nlohmann::json {
      {"pairing_id", pairing_id},
      {"pin", "1234"},
      {"name", "Client"},
    }
      .dump(),
    headers
  );
  EXPECT_EQ(post_response->status_code, "400 Bad Request");
  EXPECT_TRUE(post_response->content.string().contains("Missing CSRF token"));

  EXPECT_EQ(nvhttp::get_pending_pairings().size(), 1);
}

TEST_F(ConfigHttpTest, PairingRestApiListsAuthenticatedPendingRequests) {
  const std::string pairing_id = insert_pending_pairing();
  SimpleWeb::CaseInsensitiveMultimap headers;
  headers.emplace("Authorization", create_auth_header("testuser", "testpass"));

  const auto response = client->request("GET", "/api/pin", "", headers);
  ASSERT_EQ(response->status_code, "200 OK");
  const auto body = nlohmann::json::parse(response->content.string());
  ASSERT_EQ(body.at("pairings").size(), 1);
  EXPECT_EQ(body.at("pairings").front().at("id"), pairing_id);
  EXPECT_EQ(body.at("pairings").front().at("name"), "REST client");
  EXPECT_EQ(body.at("pairings").front().at("address"), "192.0.2.30");
  EXPECT_EQ(body.at("pairings").front().at("certificate_sha256"), TEST_CERTIFICATE_SHA256);
}

TEST_F(ConfigHttpTest, PairingRestApiRejectsMalformedFieldsWithoutConsumingRequest) {
  const std::string pairing_id = insert_pending_pairing();
  const std::array invalid_requests {
    nlohmann::json {{"pairing_id", "not-a-pairing-id"}, {"pin", "1234"}, {"name", "Client"}, {"certificate_sha256", TEST_CERTIFICATE_SHA256}},
    nlohmann::json {{"pairing_id", pairing_id}, {"pin", "1234"}, {"name", "Client"}},
    nlohmann::json {{"pairing_id", pairing_id}, {"pin", "1234"}, {"name", "Client"}, {"certificate_sha256", "invalid"}},
    nlohmann::json {{"pairing_id", pairing_id}, {"pin", "123"}, {"name", "Client"}, {"certificate_sha256", TEST_CERTIFICATE_SHA256}},
    nlohmann::json {{"pairing_id", pairing_id}, {"pin", "12a4"}, {"name", "Client"}, {"certificate_sha256", TEST_CERTIFICATE_SHA256}},
    nlohmann::json {{"pairing_id", pairing_id}, {"pin", "1234"}, {"name", ""}, {"certificate_sha256", TEST_CERTIFICATE_SHA256}},
    nlohmann::json {{"pairing_id", pairing_id}, {"pin", "1234"}, {"name", std::string(nvhttp::MAX_PAIRING_CLIENT_NAME_SIZE + 1, 'a')}, {"certificate_sha256", TEST_CERTIFICATE_SHA256}},
  };

  SimpleWeb::CaseInsensitiveMultimap headers;
  headers.emplace("Authorization", create_auth_header("testuser", "testpass"));
  headers.emplace("Content-Type", "application/json");
  for (const auto &request : invalid_requests) {
    const auto response = client->request("POST", "/api/pin", request.dump(), headers);
    EXPECT_EQ(response->status_code, "400 Bad Request");
  }

  const auto pending = nvhttp::get_pending_pairings();
  ASSERT_EQ(pending.size(), 1);
  EXPECT_EQ(pending.front().id, pairing_id);
}

TEST_F(ConfigHttpTest, PairingRestApiReportsIncompleteHandshakeAsFailure) {
  const std::string pairing_id = insert_pending_pairing();
  SimpleWeb::CaseInsensitiveMultimap headers;
  headers.emplace("Authorization", create_auth_header("testuser", "testpass"));
  headers.emplace("Content-Type", "application/json");

  const auto response = client->request(
    "POST",
    "/api/pin",
    nlohmann::json {
      {"pairing_id", pairing_id},
      {"certificate_sha256", TEST_CERTIFICATE_SHA256},
      {"pin", "9875"},
      {"name", "Client"},
    }
      .dump(),
    headers
  );
  ASSERT_EQ(response->status_code, "200 OK");
  EXPECT_FALSE(nlohmann::json::parse(response->content.string()).at("status").get<bool>());
  EXPECT_TRUE(nvhttp::get_pending_pairings().empty());
}

// Test: confighttp::authenticate() rejects invalid password
TEST_F(ConfigHttpTest, AuthenticateRejectsInvalidPassword) {
  SimpleWeb::CaseInsensitiveMultimap headers;
  headers.emplace("Authorization", create_auth_header("testuser", "wrongpass"));

  const auto response = client->request("GET", "/api/config", "", headers);
  ASSERT_EQ(response->status_code, "401 Unauthorized");
}

// Test: confighttp::authenticate() is case-insensitive for username
TEST_F(ConfigHttpTest, AuthenticateCaseInsensitiveUsername) {
  SimpleWeb::CaseInsensitiveMultimap headers;
  headers.emplace("Authorization", create_auth_header("TESTUSER", "testpass"));

  const auto response = client->request("GET", "/api/config", "", headers);
  ASSERT_EQ(response->status_code, "200 OK");
}

TEST_F(ConfigHttpTest, XsccAdminMutationChecksContentType) {
  const auto path = "/api/xscc/lease";
  const auto body = R"({"uuid":"00000000-0000-0000-0000-000000000001","lease_ms":0})";
  SimpleWeb::CaseInsensitiveMultimap headers {{"Authorization", create_auth_header("testuser", "testpass")}};

  const auto missing = client->request("POST", path, body, headers);
  EXPECT_EQ(missing->status_code, "400 Bad Request");
  EXPECT_TRUE(missing->content.string().contains("Content type not provided"));

  headers.emplace("Content-Type", "text/plain");
  const auto mismatched = client->request("POST", path, body, headers);
  EXPECT_EQ(mismatched->status_code, "400 Bad Request");
  EXPECT_TRUE(mismatched->content.string().contains("Content type mismatch"));

  headers.erase("Content-Type");
  headers.emplace("Content-Type", "application/json; charset=utf-8");
  EXPECT_EQ(client->request("POST", path, body, headers)->status_code, "200 OK");
}

TEST_F(ConfigHttpTest, XsccAdminMutationUsesCsrfTokenForCrossOrigin) {
  auto headers = authorized_json();
  const auto response = client->request("GET", "/api/csrf-token", "", headers);
  ASSERT_EQ(response->status_code, "200 OK");

  const auto token = nlohmann::json::parse(response->content.string()).at("csrf_token").get<std::string>();
  ASSERT_EQ(token.size(), 32);

  const auto path = "/api/xscc/lease";
  const auto body = R"({"uuid":"00000000-0000-0000-0000-000000000001","lease_ms":0})";
  headers.emplace("Origin", "https://example.invalid");
  headers.emplace("X-CSRF-Token", "invalid");
  const auto rejected = client->request("POST", path, body, headers);
  EXPECT_EQ(rejected->status_code, "400 Bad Request");
  EXPECT_TRUE(rejected->content.string().contains("Invalid CSRF token"));

  headers.erase("X-CSRF-Token");
  headers.emplace("X-CSRF-Token", token);
  EXPECT_EQ(client->request("POST", path, body, headers)->status_code, "200 OK");
}

TEST_F(ConfigHttpTest, XsccAdminMutationAcceptsSameOrigin) {
  const auto path = "/api/xscc/lease";
  const auto body = R"({"uuid":"00000000-0000-0000-0000-000000000001","lease_ms":0})";
  auto headers = authorized_json();

  headers.emplace("Origin", std::format("https://127.0.0.1:{}", port));
  EXPECT_EQ(client->request("POST", path, body, headers)->status_code, "200 OK");

  headers.erase("Origin");
  headers.emplace("Referer", std::format("https://127.0.0.1:{}/local", port));
  EXPECT_EQ(client->request("POST", path, body, headers)->status_code, "200 OK");
}
