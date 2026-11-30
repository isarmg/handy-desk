/**
 * @file src/httpcommon.h
 * @brief Load the streaming credentials provisioned by XSCC.
 */
#pragma once

namespace http {
  /// Load and validate the managed profile's TLS and administration files.
  int init();
}  // namespace http
