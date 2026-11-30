/**
 * @file src/httpcommon.h
 * @brief Load the streaming credentials provisioned by Handy Desk.
 */
#pragma once

namespace http {
  /// Load and validate the managed profile's TLS and administration files.
  int init();
}  // namespace http
