/**
 * @file src/main.cpp
 * @brief Definitions for the main entry point for Sunshine.
 */
// standard includes
#include <algorithm>
#include <cerrno>
#include <codecvt>
#include <csignal>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <iostream>

// platform includes
#ifdef __APPLE__
  #include <mach-o/dyld.h>
#endif
#ifndef _WIN32
  #include <fcntl.h>
  #include <sys/stat.h>
  #include <unistd.h>
#endif
#ifdef __linux__
  #include "platform/linux/graphics.h"

  #include <sys/auxv.h>
  #if defined(SUNSHINE_BUILD_DRM)
    #include "platform/linux/misc.h"
  #endif
#endif

// lib includes
#include <nlohmann/json.hpp>
#include <rs.h>
#ifdef _WIN32
  #include <libvirtualhid/license.hpp>
#endif

// local includes
#include "confighttp.h"
#include "config.h"
#include "display_device.h"
#include "entry_handler.h"
#include "globals.h"
#include "httpcommon.h"
#include "logging.h"
#include "main.h"
#include "nvhttp.h"
#include "platform/common.h"
#include "rtsp.h"
#include "video.h"

#ifdef __linux__
  #include "platform/linux/misc.h"
#endif

using namespace std::literals;

static bool write_capture_outputs(const std::filesystem::path &profile, const std::vector<std::string> &names) {
  const auto path = profile / "outputs.json";
  std::error_code error;
  const auto status = std::filesystem::symlink_status(path, error);
  if (status.type() != std::filesystem::file_type::not_found && (error || !std::filesystem::is_regular_file(status))) {
    return false;
  }
  std::ofstream output {path, std::ios::binary};
  output << nlohmann::json(names).dump() << '\n';
  output.close();
  if (!output) {
    return false;
  }
#ifndef _WIN32
  std::filesystem::permissions(path, std::filesystem::perms::owner_read | std::filesystem::perms::owner_write, error);
  return !error;
#else
  return true;
#endif
}

std::map<int, std::function<void()>> signal_handlers;  ///< Signal handlers.

/**
 * @brief Forward a POSIX signal to the registered Sunshine handler.
 *
 * @param sig Native signal number being handled.
 */
void on_signal_forwarder(int sig) {
  signal_handlers.at(sig)();
}

/**
 * @brief Register the handler invoked for a POSIX signal.
 *
 * @param sig Native signal number being handled.
 * @param fn Signal handler function to install.
 */
template<class FN>
void on_signal(int sig, FN &&fn) {
  signal_handlers.emplace(sig, std::forward<FN>(fn));

  std::signal(sig, on_signal_forwarder);
}

#ifdef _WIN32
/**
 * @brief Handle Windows session-change messages for the monitor window.
 *
 * @param hwnd Window handle receiving the Windows control event.
 * @param uMsg U msg.
 * @param wParam W param.
 * @param lParam L param.
 * @return Process or platform callback exit code.
 */
LRESULT CALLBACK SessionMonitorWindowProc(HWND hwnd, UINT uMsg, WPARAM wParam, LPARAM lParam) {
  switch (uMsg) {
    case WM_CLOSE:
      DestroyWindow(hwnd);
      return 0;
    case WM_DESTROY:
      PostQuitMessage(0);
      return 0;
    case WM_ENDSESSION:
      {
        // Terminate ourselves with a blocking exit call
        std::cout << "Received WM_ENDSESSION"sv << std::endl;
        lifetime::exit_sunshine(0, false);
        return 0;
      }
    default:
      return DefWindowProc(hwnd, uMsg, wParam, lParam);
  }
}

/**
 * @brief Handle Windows console control events for shutdown.
 *
 * @param type Protocol, message, or resource type selector.
 * @return Process or platform callback exit code.
 */
WINAPI BOOL ConsoleCtrlHandler(DWORD type) {
  if (type == CTRL_CLOSE_EVENT) {
    BOOST_LOG(info) << "Console closed handler called";
    lifetime::exit_sunshine(0, false);
  }
  return FALSE;
}
#endif

/**
 * @brief Run the main application or worker loop.
 *
 * @param argc The number of arguments.
 * @param argv The arguments.
 * @return Process or platform callback exit code.
 */
int main(int argc, char *argv[]) {
  if (argc == 2 && argv[1] == "--version"sv) {
    std::cout << PROJECT_NAME << " version: " << PROJECT_VERSION << " commit: " << PROJECT_VERSION_COMMIT << '\n';
    return 0;
  }
  if (argc != 2 || argv[1] != "--managed-host"sv) {
    std::cerr << "Start the streaming host from Handy Desk.\n";
    return 2;
  }
#ifdef _WIN32
  const auto *profile_path = _wgetenv(L"SUNSHINE_PROFILE");
  const auto standard_input = GetStdHandle(STD_INPUT_HANDLE);
  const bool owner_pipe = GetFileType(standard_input) == FILE_TYPE_PIPE;
#else
  const auto *profile_path = std::getenv("SUNSHINE_PROFILE");
  struct stat input_status {};
  const bool owner_pipe = fstat(STDIN_FILENO, &input_status) == 0 && S_ISFIFO(input_status.st_mode);
#endif
  if (!profile_path || !*profile_path || !owner_pipe) {
    std::cerr << "Missing the Handy Desk streaming profile or owner pipe.\n";
    return 2;
  }
  const std::filesystem::path profile {profile_path};

  // Keep the owner pipe independent of stdin while capture backends initialize.
#ifdef _WIN32
  HANDLE owner_input;
  const auto process = GetCurrentProcess();
  if (!DuplicateHandle(process, standard_input, process, &owner_input, 0, FALSE, DUPLICATE_SAME_ACCESS)) {
#else
  const auto owner_input = fcntl(STDIN_FILENO, F_DUPFD_CLOEXEC, 3);
  if (owner_input < 0) {
#endif
    std::cerr << "Could not preserve the Handy Desk owner pipe.\n";
    return 2;
  }
  const auto close_owner_input = [owner_input]() {
#ifdef _WIN32
    CloseHandle(owner_input);
#else
    close(owner_input);
#endif
  };
  auto owner_input_guard = util::fail_guard(close_owner_input);

#ifdef __linux__
  const bool privileged_execution = getauxval(AT_SECURE) != 0 || platf::has_elevated_privileges(true);
  if (privileged_execution && !platf::sanitize_process_environment()) {
    std::cerr << "Failed to sanitize the environment for privileged execution: " << std::strerror(errno) << '\n';
    return 1;
  }
#endif

#ifdef __APPLE__
  // Bundle assets are referenced relative to the executable
  // (e.g. ../Resources/assets), so anchor cwd to Contents/MacOS.
  {
    char executable[2048];
    uint32_t size = sizeof(executable);
    if (_NSGetExecutablePath(executable, &size) == 0) {
      std::error_code ec;
      auto exec_dir = std::filesystem::weakly_canonical(std::filesystem::path {executable}, ec).parent_path();
      if (!ec) {
        std::filesystem::current_path(exec_dir, ec);
      }
      if (ec) {
        std::cerr << "Failed to set working directory to executable path: " << ec.message() << '\n';
      }
    }
  }
#endif
#if defined(__linux__)
  // On Linux, child threads inherit capabilities from the parent at creation time.
  // We ensure the privileged worker starts while capabilities are still held,
  // and then immediately strip global privileges from the main thread and future tasks.
  // Please ensure that these calls remain ordered as early as possible in startup initialization.
  #if defined(SUNSHINE_BUILD_DRM)
  platf::kms::ensure_privileged_drm_worker_started();
  #endif
  // Check and drop capabilities but use 'false' to retain CAP_SYS_NICE for EGL high priority contexts
  if (platf::has_elevated_privileges(false)) {
    platf::drop_elevated_privileges(false);
  }

  // Next, initialize privileged EGL worker thread
  egl::ensure_privileged_egl_worker_started();
  // Finally, check and drop all capabilities via 'true', which includes CAP_SYS_NICE.
  if (platf::has_elevated_privileges(true)) {
    platf::drop_elevated_privileges(true);
  }
#endif

  task_pool_util::TaskPool::task_id_t force_shutdown = nullptr;

#ifdef _WIN32
  // Avoid searching the PATH in case a user has configured their system insecurely
  // by placing a user-writable directory in the system-wide PATH variable.
  SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);

  setlocale(LC_ALL, "C");
#endif

#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wdeprecated-declarations"
  // Use UTF-8 conversion for the default C++ locale (used by boost::log)
  std::locale::global(std::locale(std::locale(), new std::codecvt_utf8<wchar_t>));
#pragma GCC diagnostic pop

  if (!config::initialize_managed(profile)) {
    std::cerr << "Invalid Handy Desk streaming profile.\n";
    return 2;
  }
  const bool primary_profile = config::sunshine.port == config::managed_base_port;

  mail::man = std::make_shared<safe::mail_raw_t>();

  auto log_deinit_guard = logging::init(config::sunshine.min_log_level, config::sunshine.log_file);
  if (!log_deinit_guard) {
    BOOST_LOG(error) << "Logging failed to initialize"sv;
  }

  // logging can begin at this point
  // Messages before this point appear only on standard output.
  // the version should be printed to the log before anything else
  BOOST_LOG(info) << PROJECT_NAME << " version: " << PROJECT_VERSION << " commit: " << PROJECT_VERSION_COMMIT;

  // Log publisher metadata
  log_publisher_data();

  if (http::init()) {
    BOOST_LOG(fatal) << "Handy Desk streaming credentials could not be loaded"sv;
    return 1;
  }

#ifdef _WIN32
  if (primary_profile) {
    config::select_all_gamepad_drivers_if_licensed(lvh::get_license_status().license.licensed());
  }
#endif

  // Adding guard here first as it also performs recovery after crash,
  // otherwise people could theoretically end up without display output.
  // It also should be destroyed before forced shutdown to expedite the cleanup.
  auto display_device_deinit_guard = display_device::init(profile / "display_device.state", config::video);
  if (!display_device_deinit_guard) {
    BOOST_LOG(error) << "Display device session failed to initialize"sv;
  }

#ifdef _WIN32
  // Modify relevant NVIDIA control panel settings if the system has corresponding gpu
  if (primary_profile && nvprefs_instance.load()) {
    // Restore global settings to the undo file left by improper termination of sunshine.exe
    nvprefs_instance.restore_from_and_delete_undo_file_if_exists();
    // Modify application settings for sunshine.exe
    nvprefs_instance.modify_application_profile();
    // Modify global settings, undo file is produced in the process to restore after improper termination
    nvprefs_instance.modify_global_profile();
    // Unload dynamic library to survive driver re-installation
    nvprefs_instance.unload();
  }
  auto nvprefs_guard = util::fail_guard([primary_profile]() {
    if (primary_profile && nvprefs_instance.owning_undo_file() && nvprefs_instance.load()) {
      nvprefs_instance.restore_global_profile();
      nvprefs_instance.unload();
    }
  });

  // Wait as long as possible to terminate Sunshine.exe during logoff/shutdown
  SetProcessShutdownParameters(0x100, SHUTDOWN_NORETRY);

  // We must create a hidden window to receive shutdown notifications since we load gdi32.dll
  std::promise<HWND> session_monitor_hwnd_promise;
  auto session_monitor_hwnd_future = session_monitor_hwnd_promise.get_future();
  std::promise<void> session_monitor_join_thread_promise;
  auto session_monitor_join_thread_future = session_monitor_join_thread_promise.get_future();

  std::jthread session_monitor_thread([&]() {
    platf::set_thread_name("session_monitor");
    session_monitor_join_thread_promise.set_value_at_thread_exit();

    WNDCLASSA wnd_class {};
    wnd_class.lpszClassName = "SunshineSessionMonitorClass";
    wnd_class.lpfnWndProc = SessionMonitorWindowProc;
    if (!RegisterClassA(&wnd_class)) {
      session_monitor_hwnd_promise.set_value(nullptr);
      BOOST_LOG(error) << "Failed to register session monitor window class"sv << std::endl;
      return;
    }

    auto wnd = CreateWindowExA(
      0,
      wnd_class.lpszClassName,
      "Sunshine Session Monitor Window",
      0,
      CW_USEDEFAULT,
      CW_USEDEFAULT,
      CW_USEDEFAULT,
      CW_USEDEFAULT,
      nullptr,
      nullptr,
      nullptr,
      nullptr
    );

    session_monitor_hwnd_promise.set_value(wnd);

    if (!wnd) {
      BOOST_LOG(error) << "Failed to create session monitor window"sv << std::endl;
      return;
    }

    ShowWindow(wnd, SW_HIDE);

    // Run the message loop for our window
    MSG msg {};
    while (GetMessage(&msg, nullptr, 0, 0) > 0) {
      TranslateMessage(&msg);
      DispatchMessage(&msg);
    }
  });

  auto session_monitor_join_thread_guard = util::fail_guard([&]() {
    if (session_monitor_hwnd_future.wait_for(1s) == std::future_status::ready) {
      if (HWND session_monitor_hwnd = session_monitor_hwnd_future.get()) {
        PostMessage(session_monitor_hwnd, WM_CLOSE, 0, 0);
      }

      if (session_monitor_join_thread_future.wait_for(1s) == std::future_status::ready) {
        session_monitor_thread.join();
        return;
      } else {
        BOOST_LOG(warning) << "session_monitor_join_thread_future reached timeout";
      }
    } else {
      BOOST_LOG(warning) << "session_monitor_hwnd_future reached timeout";
    }

    session_monitor_thread.detach();
  });

#endif

  task_pool.start(1);

  // Create signal handler after logging has been initialized
  auto shutdown_event = mail::man->event<bool>(mail::shutdown);
  on_signal(SIGINT, [&force_shutdown, &display_device_deinit_guard, shutdown_event]() {
    BOOST_LOG(info) << "Interrupt handler called"sv;

    auto task = []() {
      BOOST_LOG(fatal) << "10 seconds passed, yet Sunshine's still running: Forcing shutdown"sv;
      logging::log_flush();
      lifetime::debug_trap();
    };
    force_shutdown = task_pool.pushDelayed(task, 10s).task_id;

    // Break out of the main loop
    shutdown_event->raise(true);

    display_device_deinit_guard = nullptr;
  });

  on_signal(SIGTERM, [&force_shutdown, &display_device_deinit_guard, shutdown_event]() {
    BOOST_LOG(info) << "Terminate handler called"sv;

    auto task = []() {
      BOOST_LOG(fatal) << "10 seconds passed, yet Sunshine's still running: Forcing shutdown"sv;
      logging::log_flush();
      lifetime::debug_trap();
    };
    force_shutdown = task_pool.pushDelayed(task, 10s).task_id;

    // Break out of the main loop
    shutdown_event->raise(true);

    display_device_deinit_guard = nullptr;
  });

#ifdef _WIN32
  // Terminate gracefully on Windows when console window is closed
  SetConsoleCtrlHandler(ConsoleCtrlHandler, TRUE);
#endif

  // Keep local diagnostics available if the streaming platform fails to initialize.

  auto platf_deinit_guard = platf::init();
  if (!platf_deinit_guard) {
    BOOST_LOG(error) << "Platform failed to initialize"sv;
  }

  reed_solomon_init();
  auto input_deinit_guard = input::init();

  if (config::input.controller && input::probe_gamepads()) {
    BOOST_LOG(warning) << "No gamepad input is available"sv;
  }

  if (video::probe_encoders()) {
    BOOST_LOG(error) << "Video failed to find working encoder"sv;
    if (config::video.output_name_exact) {
      return 1;
    }
  }

  if (primary_profile) {
    auto outputs = video::managed_output_names();
    if (config::video.output_name_exact) {
      const auto selected = std::ranges::find(outputs, config::video.output_name);
      if (selected == outputs.end()) {
        BOOST_LOG(error) << "Configured capture output is no longer available"sv;
        return 1;
      }
      std::rotate(outputs.begin(), selected, selected + 1);
    } else if (!outputs.empty()) {
      config::video.output_name = outputs.front();
      config::video.output_name_exact = true;
    }
    if (outputs.size() > config::managed_output_limit) {
      outputs.resize(config::managed_output_limit);
    }
    if (!write_capture_outputs(profile, outputs)) {
      BOOST_LOG(error) << "Unable to publish managed capture outputs"sv;
      return 1;
    }
  }

  // FIXME: Temporary workaround: Simple-Web_server needs to be updated or replaced
  if (shutdown_event->peek()) {
    return lifetime::desired_exit_code;
  }

  std::thread([owner_input, close_owner_input, shutdown_event]() {
    char buffer[128];
#ifdef _WIN32
    DWORD received;
    while (ReadFile(owner_input, buffer, sizeof(buffer), &received, nullptr) && received) {}
#else
    ssize_t received;
    do {
      received = read(owner_input, buffer, sizeof(buffer));
    } while (received > 0 || (received < 0 && errno == EINTR));
#endif
    close_owner_input();
    shutdown_event->raise(true);
  }).detach();
  owner_input_guard.disable();

  nvhttp::initialize_client_state();
  std::jthread httpThread {nvhttp::start};
  std::jthread configThread {confighttp::start};
  std::jthread rtspThread {rtsp_stream::start};

#ifdef _WIN32
  if (is_gamestream_enabled()) {
    BOOST_LOG(warning) << "NVIDIA GameStream is enabled and can conflict with Handy Desk streaming ports."sv;
  }
#endif

  shutdown_event->view();

  httpThread.join();
  configThread.join();
  rtspThread.join();

  task_pool.stop();
  task_pool.join();

  return lifetime::desired_exit_code;
}
