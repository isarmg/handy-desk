/**
 * @file tests/unit/test_config.cpp
 * @brief Tests for internal streaming configuration.
 */

// test includes
#include "../tests_common.h"

// standard includes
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
