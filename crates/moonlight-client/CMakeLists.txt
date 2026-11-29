cmake_minimum_required(VERSION 3.16)
project(xscc_moonlight_client LANGUAGES C)

find_package(OpenSSL 1.0.2 REQUIRED COMPONENTS Crypto)
file(GENERATE OUTPUT "${CMAKE_BINARY_DIR}/libcrypto-$<CONFIG>.txt" CONTENT "$<TARGET_FILE:OpenSSL::Crypto>")

set(BUILD_SHARED_LIBS OFF)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)
set(ENET_NO_INSTALL ON CACHE BOOL "" FORCE)
add_subdirectory(upstream/moonlight-common-c)

# XSCC connects to known hosts and does not expose external connectivity probes.
get_target_property(MOONLIGHT_SOURCES moonlight-common-c SOURCES)
list(REMOVE_ITEM MOONLIGHT_SOURCES src/ConnectionTester.c src/SimpleStun.c)
set_property(TARGET moonlight-common-c PROPERTY SOURCES "${MOONLIGHT_SOURCES}")

add_library(xscc_moonlight_bridge STATIC src/bridge.c)
target_compile_features(xscc_moonlight_bridge PRIVATE c_std_11)
target_link_libraries(xscc_moonlight_bridge PRIVATE moonlight-common-c)
