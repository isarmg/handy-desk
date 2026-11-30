/**
 * @file tests/unit/test_nvhttp_client_auth.cpp
 * @brief Test exact paired-client certificate authorization and persistence.
 */

#include "../certificate_test_utils.h"
#include "../tests_common.h"

// standard includes
#include <atomic>
#include <chrono>
#include <filesystem>
#include <thread>
#include <vector>

// lib includes
#include <boost/algorithm/string/case_conv.hpp>

// local includes
#include <src/config.h>
#include <src/nvhttp.h>
#include <src/rtsp.h>

namespace fs = std::filesystem;
using namespace std::chrono_literals;

/**
 * @brief Isolate paired-client authorization tests from the user's Sunshine state.
 */
class ClientAuthorizationTest: public BaseTest {
protected:
  /**
   * @brief Redirect persisted client state to the test build directory.
   */
  void SetUp() override {
    BaseTest::SetUp();
    original_state_file = config::nvhttp.file_state;
    original_fresh_state = config::sunshine.flags[config::flag::FRESH_STATE];
    state_file = fs::path {SUNSHINE_TEST_BIN_DIR} / "client_authorization_state.json";

    config::nvhttp.file_state = state_file.string();
    config::sunshine.flags[config::flag::FRESH_STATE] = false;
    nvhttp::test_support::reset_client_state();

    std::error_code remove_error;
    fs::remove(state_file, remove_error);
  }

  /**
   * @brief Remove test state and restore the caller's configuration.
   */
  void TearDown() override {
    nvhttp::test_support::reset_client_state();
    std::error_code remove_error;
    fs::remove(state_file, remove_error);

    config::nvhttp.file_state = original_state_file;
    config::sunshine.flags[config::flag::FRESH_STATE] = original_fresh_state;
    BaseTest::TearDown();
  }

private:
  fs::path state_file;  ///< Task-specific persisted state fixture.
  std::string original_state_file;  ///< State-file setting restored after each test.
  bool original_fresh_state;  ///< Fresh-state flag restored after each test.
};

TEST_F(ClientAuthorizationTest, CanonicalIdentityFailsClosedAndTracksEnableState) {
  const auto paired_credentials = test_utils::certificates::generate_ca_credentials();
  const auto crlf_certificate = test_utils::certificates::to_crlf_pem(paired_credentials.x509);
  const auto unknown_credentials = crypto::gen_creds("Sunshine Unknown Client", 2048);
  const auto uuid = nvhttp::test_support::add_client("paired", crlf_certificate, true);

  ASSERT_FALSE(uuid.empty());
  EXPECT_EQ(nvhttp::get_cert_by_uuid(uuid), paired_credentials.x509);
  const auto clients = nvhttp::get_all_clients();
  ASSERT_EQ(clients.size(), 1);
  EXPECT_TRUE(nvhttp::is_valid_certificate_sha256(clients[0].at("certificate_sha256").get<std::string>()));
  EXPECT_TRUE(nvhttp::test_support::authorize_client_certificate(paired_credentials.x509));
  EXPECT_TRUE(nvhttp::test_support::authorize_client_certificate(crlf_certificate));
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(unknown_credentials.x509));
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate("not a certificate"));

  ASSERT_TRUE(nvhttp::set_client_enabled(uuid, false));
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(paired_credentials.x509));
  ASSERT_TRUE(nvhttp::set_client_enabled(uuid, true));
  EXPECT_TRUE(nvhttp::test_support::authorize_client_certificate(paired_credentials.x509));
}

TEST_F(ClientAuthorizationTest, DerivedLeafDoesNotInheritPairedAuthorization) {
  const auto paired_credentials = test_utils::certificates::generate_ca_credentials();
  const auto derived_credentials = test_utils::certificates::generate_derived_leaf(paired_credentials);
  const auto uuid = nvhttp::test_support::add_client("paired issuer", paired_credentials.x509, true);

  ASSERT_FALSE(uuid.empty());
  EXPECT_TRUE(nvhttp::test_support::authorize_client_certificate(paired_credentials.x509));
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(derived_credentials.x509));

  ASSERT_TRUE(nvhttp::set_client_enabled(uuid, false));
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(paired_credentials.x509));
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(derived_credentials.x509));
}

TEST_F(ClientAuthorizationTest, MultipleClientsPersistAndUnpairIndependently) {
  const auto enabled_credentials = test_utils::certificates::generate_ca_credentials("Sunshine Enabled Client");
  const auto disabled_credentials = crypto::gen_creds("Sunshine Disabled Client", 2048);
  const auto expired_credentials = test_utils::certificates::expire_credentials(
    test_utils::certificates::generate_ca_credentials("Sunshine Expired Client")
  );

  const auto enabled_uuid = nvhttp::test_support::add_client("enabled", enabled_credentials.x509, true);
  const auto disabled_uuid = nvhttp::test_support::add_client("disabled", disabled_credentials.x509, false);
  const auto expired_uuid = nvhttp::test_support::add_client("expired", expired_credentials.x509, true);
  ASSERT_FALSE(enabled_uuid.empty());
  ASSERT_FALSE(disabled_uuid.empty());
  ASSERT_FALSE(expired_uuid.empty());
  EXPECT_EQ(nvhttp::get_all_clients().size(), 3);

  EXPECT_TRUE(nvhttp::test_support::authorize_client_certificate(enabled_credentials.x509));
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(disabled_credentials.x509));
  EXPECT_TRUE(nvhttp::test_support::authorize_client_certificate(expired_credentials.x509));

  nvhttp::test_support::reset_client_state();
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(enabled_credentials.x509));
  nvhttp::test_support::reload_client_state();

  EXPECT_TRUE(nvhttp::test_support::authorize_client_certificate(enabled_credentials.x509));
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(disabled_credentials.x509));
  EXPECT_TRUE(nvhttp::test_support::authorize_client_certificate(expired_credentials.x509));

  ASSERT_TRUE(nvhttp::set_client_enabled(disabled_uuid, true));
  EXPECT_TRUE(nvhttp::test_support::authorize_client_certificate(disabled_credentials.x509));
  ASSERT_TRUE(nvhttp::unpair_client(enabled_uuid));
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(enabled_credentials.x509));

  nvhttp::erase_all_clients();
  nvhttp::test_support::reset_client_state();
  nvhttp::test_support::reload_client_state();
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(disabled_credentials.x509));
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(expired_credentials.x509));
}

TEST_F(ClientAuthorizationTest, DuplicateCertificateIdentityFailsClosed) {
  const auto credentials = test_utils::certificates::generate_ca_credentials();
  ASSERT_FALSE(nvhttp::test_support::add_client("first", credentials.x509, true).empty());
  ASSERT_FALSE(nvhttp::test_support::add_client("second", credentials.x509, true).empty());

  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(credentials.x509));
}

TEST_F(ClientAuthorizationTest, AcceptsCanonicalLowercaseClientUuidFromManagedHost) {
  const auto credentials = test_utils::certificates::generate_ca_credentials();
  const auto stored_uuid = nvhttp::test_support::add_client("managed", credentials.x509, true);
  ASSERT_FALSE(stored_uuid.empty());
  const auto uuid = boost::to_lower_copy(stored_uuid);

  EXPECT_FALSE(nvhttp::get_cert_by_uuid(uuid).empty());
  ASSERT_TRUE(nvhttp::set_stream_lease(uuid, 5000ms));
  const auto lease = nvhttp::test_support::stream_authorization(credentials.x509);
  ASSERT_TRUE(lease);
  EXPECT_TRUE(lease->valid());
  EXPECT_TRUE(nvhttp::set_stream_lease(uuid, 0ms));
  EXPECT_FALSE(nvhttp::test_support::stream_authorization(credentials.x509));
  EXPECT_TRUE(nvhttp::set_client_enabled(uuid, false));
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(credentials.x509));
}

TEST_F(ClientAuthorizationTest, RevokedPendingLaunchCannotBeRevivedByReenablingTheClient) {
  const auto first = test_utils::certificates::generate_ca_credentials("first client");
  const auto second = test_utils::certificates::generate_ca_credentials("second client");
  const auto first_uuid = nvhttp::test_support::add_client("first", first.x509, true);
  const auto second_uuid = nvhttp::test_support::add_client("second", second.x509, true);
  ASSERT_FALSE(first_uuid.empty());
  ASSERT_FALSE(second_uuid.empty());
  ASSERT_TRUE(nvhttp::set_stream_lease(first_uuid, 5000ms));
  ASSERT_TRUE(nvhttp::set_stream_lease(second_uuid, 5000ms));

  auto pending = std::make_shared<rtsp_stream::launch_session_t>();
  pending->id = 1;
  pending->client_cert = first.x509;
  pending->client_authorization = nvhttp::test_support::stream_authorization(first.x509);
  ASSERT_TRUE(rtsp_stream::launch_session_raise(pending));
  ASSERT_TRUE(nvhttp::set_client_enabled(first_uuid, false));
  EXPECT_FALSE(pending->authorized());
  EXPECT_FALSE(nvhttp::set_stream_lease(first_uuid, 5000ms));
  ASSERT_TRUE(nvhttp::set_client_enabled(first_uuid, true));
  EXPECT_FALSE(pending->authorized());
  EXPECT_FALSE(rtsp_stream::launch_session_raise(pending));
  EXPECT_FALSE(nvhttp::test_support::stream_authorization(first.x509));
  ASSERT_TRUE(nvhttp::set_stream_lease(first_uuid, 5000ms));
  EXPECT_NE(nvhttp::test_support::stream_authorization(first.x509), pending->client_authorization);

  auto other = std::make_shared<rtsp_stream::launch_session_t>();
  other->id = 2;
  other->client_cert = second.x509;
  other->client_authorization = nvhttp::test_support::stream_authorization(second.x509);
  ASSERT_TRUE(rtsp_stream::launch_session_raise(other));
  EXPECT_FALSE(rtsp_stream::terminate_sessions_by_cert(first.x509));
  EXPECT_TRUE(rtsp_stream::has_sessions());
  EXPECT_TRUE(rtsp_stream::terminate_sessions_by_cert(second.x509));
  EXPECT_FALSE(rtsp_stream::has_sessions());
}

TEST_F(ClientAuthorizationTest, StreamLeaseExpiresWithoutRestoringAuthorityFromPairing) {
  const auto client = test_utils::certificates::generate_ca_credentials();
  const auto uuid = nvhttp::test_support::add_client("managed client", client.x509, true);
  ASSERT_FALSE(uuid.empty());
  ASSERT_TRUE(nvhttp::test_support::authorize_client_certificate(client.x509));
  EXPECT_FALSE(nvhttp::test_support::stream_authorization(client.x509));

  ASSERT_TRUE(nvhttp::set_stream_lease(uuid, 1ms));
  const auto expired = nvhttp::test_support::stream_authorization(client.x509);
  ASSERT_TRUE(expired);
  std::this_thread::sleep_for(10ms);
  EXPECT_FALSE(expired->valid());
  ASSERT_TRUE(nvhttp::set_stream_lease(uuid, 5000ms));
  const auto renewed = nvhttp::test_support::stream_authorization(client.x509);
  ASSERT_TRUE(renewed);
  EXPECT_TRUE(renewed->valid());
  EXPECT_NE(renewed, expired);
  EXPECT_FALSE(expired->valid());

  ASSERT_TRUE(nvhttp::set_stream_lease(uuid, 0ms));
  EXPECT_FALSE(renewed->valid());
  EXPECT_FALSE(nvhttp::test_support::stream_authorization(client.x509));
  ASSERT_TRUE(nvhttp::set_stream_lease(uuid, 5000ms));
  nvhttp::test_support::reload_client_state();
  EXPECT_TRUE(nvhttp::test_support::authorize_client_certificate(client.x509));
  EXPECT_FALSE(nvhttp::test_support::stream_authorization(client.x509));
}

TEST_F(ClientAuthorizationTest, ConcurrentStateChangesRemainConsistent) {
  const auto credentials = test_utils::certificates::generate_ca_credentials();
  const auto uuid = nvhttp::test_support::add_client("concurrent", credentials.x509, true);
  ASSERT_FALSE(uuid.empty());

  std::atomic_bool operations_succeeded {true};
  std::vector<std::jthread> workers;
  for (std::size_t worker = 0; worker < 4; ++worker) {
    workers.emplace_back([&operations_succeeded, uuid, certificate = credentials.x509, worker]() {
      for (std::size_t iteration = 0; iteration < 8; ++iteration) {
        if (!nvhttp::set_client_enabled(uuid, (worker + iteration) % 2 == 0)) {
          operations_succeeded = false;
        }
        static_cast<void>(nvhttp::test_support::authorize_client_certificate(certificate));
      }
    });
  }
  workers.clear();

  EXPECT_TRUE(operations_succeeded);
  ASSERT_TRUE(nvhttp::set_client_enabled(uuid, false));
  EXPECT_FALSE(nvhttp::test_support::authorize_client_certificate(credentials.x509));
}
