/**
 * @file src/confighttp.h
 * @brief Private HTTPS administration for the Handy Desk-managed Sunshine host.
 */
#pragma once

#include <Simple-Web-Server/server_https.hpp>

namespace confighttp {
  constexpr auto PORT_HTTPS = 1;  ///< Admin port offset from the Sunshine base port.
  using https_server_t = SimpleWeb::Server<SimpleWeb::HTTPS>;

  /// Bind the administration listener to IPv4 loopback and install the Handy Desk routes.
  void configure_managed_admin(https_server_t &server);

  void start();
}  // namespace confighttp
