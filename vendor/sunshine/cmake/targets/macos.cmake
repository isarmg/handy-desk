# macos specific target definitions

set_target_properties(sunshine PROPERTIES
        OUTPUT_NAME "${CMAKE_PROJECT_NAME}"
        MACOSX_BUNDLE_BUNDLE_NAME "${CMAKE_PROJECT_NAME}"
        MACOSX_BUNDLE_GUI_IDENTIFIER "${PROJECT_FQDN}"
        MACOSX_BUNDLE_INFO_PLIST "${APPLE_PLIST_FILE}"
        MACOSX_BUNDLE_ICON_FILE "sunshine.icns"
        MACOSX_BUNDLE_SHORT_VERSION_STRING "${PROJECT_VERSION}"
        MACOSX_BUNDLE_BUNDLE_VERSION "${PROJECT_VERSION}")

# Tell linker to dynamically load these symbols at runtime, in case they're unavailable:
target_link_options(sunshine PRIVATE -Wl,-U,_CGPreflightScreenCaptureAccess -Wl,-U,_CGRequestScreenCaptureAccess)
