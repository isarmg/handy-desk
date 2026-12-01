/**
 * @file tests/unit/test_config.cpp
 * @brief Tests for internal streaming configuration.
 */

// test includes
#include "../tests_common.h"

// standard includes
#include <chrono>
#include <filesystem>
#include <fstream>
#include <string>
#include <utility>

// local includes
#include <src/config.h>

using namespace std::literals;

using NvencPresetNameParam = std::pair<int, std::string_view>;

/**
 * @brief Parameterized coverage for FFmpeg's symbolic NVENC preset names.
 */
struct NvencPresetNameTest: testing::TestWithParam<NvencPresetNameParam> {};

TEST_P(NvencPresetNameTest, UsesStableSymbolicName) {
  const auto &[quality_preset, expected] = GetParam();

  EXPECT_EQ(expected, config::nv::ffmpeg_preset_from_quality(quality_preset));
}

INSTANTIATE_TEST_SUITE_P(
  NvencQualityPresets,
  NvencPresetNameTest,
  testing::Values(
    NvencPresetNameParam {1, "p1"sv},
    NvencPresetNameParam {2, "p2"sv},
    NvencPresetNameParam {3, "p3"sv},
    NvencPresetNameParam {4, "p4"sv},
    NvencPresetNameParam {5, "p5"sv},
    NvencPresetNameParam {6, "p6"sv},
    NvencPresetNameParam {7, "p7"sv}
  )
);

class GamepadPolicyTest: public testing::Test {
protected:
  void SetUp() override {
    original_gamepad_driver = std::move(config::input.gamepad_driver);
    config::input.gamepad_driver.clear();
  }

  void TearDown() override {
    config::input.gamepad_driver = std::move(original_gamepad_driver);
  }

private:
  std::string original_gamepad_driver;
};

TEST_F(GamepadPolicyTest, SelectsAvailableDriversOnlyOnLicensedMachines) {
  EXPECT_FALSE(config::select_all_gamepad_drivers_if_licensed(false));
  EXPECT_TRUE(config::input.gamepad_driver.empty());

  EXPECT_TRUE(config::select_all_gamepad_drivers_if_licensed(true));
  EXPECT_EQ(config::input.gamepad_driver, config::GAMEPAD_DRIVER_ALL);
  EXPECT_FALSE(config::select_all_gamepad_drivers_if_licensed(true));
}

class ManagedProfileTest: public testing::Test {
protected:
  void SetUp() override {
    profile = std::filesystem::temp_directory_path() /
              ("sunshine-capture-" + std::to_string(std::chrono::steady_clock::now().time_since_epoch().count()));
    ASSERT_TRUE(std::filesystem::create_directory(profile));
    std::filesystem::permissions(profile, std::filesystem::perms::owner_all);
  }

  void TearDown() override {
    config::video = original_video;
    config::audio = original_audio;
    config::input = original_input;
    config::nvhttp = original_nvhttp;
    config::sunshine = original_sunshine;
    std::filesystem::remove_all(profile);
  }

  void write_settings(std::string_view settings) {
    std::ofstream file {profile / "capture.json", std::ios::binary};
    file << settings;
    file.close();
    ASSERT_TRUE(file);
  }

  std::filesystem::path profile;

private:
  config::video_t original_video = config::video;
  config::audio_t original_audio = config::audio;
  config::input_t original_input = config::input;
  config::nvhttp_t original_nvhttp = config::nvhttp;
  config::sunshine_t original_sunshine = config::sunshine;
};

TEST_F(ManagedProfileTest, KeepsDefaultProfileWithoutCaptureSettings) {
  ASSERT_TRUE(config::initialize_managed(profile));
  EXPECT_EQ(config::sunshine.port, 47989);
  EXPECT_FALSE(config::video.output_name_exact);
  EXPECT_TRUE(config::audio.stream);
  EXPECT_TRUE(config::input.controller);
}

TEST_F(ManagedProfileTest, IsolatesSecondaryCaptureAndAdminPort) {
  write_settings(R"({"base_port":48021,"output_name":"card0/HDMI-A-1"})");
  ASSERT_TRUE(config::initialize_managed(profile));
  EXPECT_EQ(config::sunshine.port, 48021);
  EXPECT_EQ(config::video.output_name, "card0/HDMI-A-1");
  EXPECT_TRUE(config::video.output_name_exact);
  EXPECT_FALSE(config::audio.stream);
  EXPECT_FALSE(config::audio.install_steam_drivers);
  EXPECT_FALSE(config::input.controller);
#ifdef __APPLE__
  EXPECT_FALSE(config::input.mouse);
#endif
  EXPECT_EQ(config::sunshine.csrf_allowed_origins.back(), "https://[::1]:48022");
}

TEST_F(ManagedProfileTest, RejectsInvalidCaptureSettings) {
  for (const auto settings : {
         R"({"base_port":47990,"output_name":"DP-1"})"sv,
         R"({"base_port":48245,"output_name":"DP-1"})"sv,
         R"({"base_port":18446744073709534069,"output_name":"DP-1"})"sv,
         R"({"base_port":48021,"output_name":""})"sv,
         R"({"base_port":48021,"output_name":"DP-1\n"})"sv,
         R"({"base_port":48021,"output_name":"DP-1\u0085"})"sv,
       }) {
    write_settings(settings);
    EXPECT_FALSE(config::initialize_managed(profile)) << settings;
  }
}
