# - Try to find Systemd
# Once done this will define
#
# SYSTEMD_FOUND - system has systemd
# SYSTEMD_USER_UNIT_INSTALL_DIR - the systemd system unit install directory
# SYSTEMD_SYSTEM_UNIT_INSTALL_DIR - the systemd user unit install directory
# SYSTEMD_MODULES_LOAD_DIR - the systemd modules-load.d directory

IF (NOT WIN32)

    find_package(PkgConfig QUIET)
    if(PKG_CONFIG_FOUND)
        pkg_check_modules(SYSTEMD "systemd")
    endif()

    if (SYSTEMD_FOUND)
        pkg_get_variable(SYSTEMD_USER_UNIT_INSTALL_DIR systemd systemd_user_unit_dir)
        pkg_get_variable(SYSTEMD_SYSTEM_UNIT_INSTALL_DIR systemd systemd_system_unit_dir)
        pkg_get_variable(SYSTEMD_MODULES_LOAD_DIR systemd modules_load_dir)

        mark_as_advanced(
                SYSTEMD_USER_UNIT_INSTALL_DIR
                SYSTEMD_SYSTEM_UNIT_INSTALL_DIR
                SYSTEMD_MODULES_LOAD_DIR
        )

    endif ()

ENDIF ()
