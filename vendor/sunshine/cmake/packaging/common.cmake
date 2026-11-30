# Runtime resources for the helper staged by XSCC's desktop packager.
if(APPLE)
    include(${CMAKE_MODULE_PATH}/packaging/macos.cmake)
elseif(WIN32)
    file(COPY "${SUNSHINE_SOURCE_ASSETS_DIR}/windows/assets/"
         DESTINATION "${CMAKE_BINARY_DIR}/assets")
else()
    file(COPY "${SUNSHINE_SOURCE_ASSETS_DIR}/linux/assets/"
         DESTINATION "${CMAKE_BINARY_DIR}/assets")
endif()
