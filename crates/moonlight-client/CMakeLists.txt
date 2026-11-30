cmake_minimum_required(VERSION 3.16)
project(moonlight_client LANGUAGES C)

if(NOT EXISTS "${MOONLIGHT_OPENSSL_INCLUDE_DIR}/openssl/crypto.h")
    message(FATAL_ERROR "Moonlight needs the target OpenSSL headers provided by Cargo")
endif()

if(NOT CMAKE_SYSTEM_NAME STREQUAL MOONLIGHT_TARGET_SYSTEM)
    message(FATAL_ERROR "CMake is targeting ${CMAKE_SYSTEM_NAME}; Cargo needs ${MOONLIGHT_TARGET_SYSTEM}")
endif()

set(BUILD_SHARED_LIBS OFF)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)
set(ENET_NO_INSTALL ON CACHE BOOL "" FORCE)
add_subdirectory(upstream/moonlight-common-c)

# Handy Desk connects to known hosts and does not expose external connectivity probes.
get_target_property(MOONLIGHT_SOURCES moonlight-common-c SOURCES)
list(REMOVE_ITEM MOONLIGHT_SOURCES src/ConnectionTester.c src/SimpleStun.c)
set_property(TARGET moonlight-common-c PROPERTY SOURCES "${MOONLIGHT_SOURCES}")

add_library(moonlight_bridge STATIC src/bridge.c)
target_compile_features(moonlight_bridge PRIVATE c_std_11)
target_link_libraries(moonlight_bridge PRIVATE moonlight-common-c)
