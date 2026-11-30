/**
 * @file src/httpcommon.cpp
 * @brief Load the streaming credentials provisioned by Handy Desk.
 */
#define BOOST_BIND_GLOBAL_PLACEHOLDERS

#include <filesystem>

#include <boost/property_tree/json_parser.hpp>

#include "config.h"
#include "httpcommon.h"
#include "logging.h"

namespace http {
  int init() {
    std::error_code error;
    for (const auto *file : {&config::nvhttp.pkey, &config::nvhttp.cert, &config::sunshine.credentials_file}) {
      if (!std::filesystem::is_regular_file(std::filesystem::symlink_status(*file, error))) {
        return -1;
      }
    }
    try {
      boost::property_tree::ptree tree;
      boost::property_tree::read_json(config::sunshine.credentials_file, tree);
      config::sunshine.username = tree.get<std::string>("username");
      config::sunshine.password = tree.get<std::string>("password");
      config::sunshine.salt = tree.get<std::string>("salt");
      if (config::sunshine.username.empty() || config::sunshine.password.size() != 64 ||
          config::sunshine.salt.empty()) {
        return -1;
      }
    } catch (const std::exception &) {
      return -1;
    }
    return 0;
  }
}  // namespace http
