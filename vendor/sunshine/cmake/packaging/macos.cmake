# XSCC embeds this bundle and signs it with the desktop packaging tools.
install(TARGETS sunshine BUNDLE DESTINATION .)
install(FILES "${SUNSHINE_SOURCE_ASSETS_DIR}/macos/build/sunshine.icns"
        DESTINATION "${CMAKE_PROJECT_NAME}.app/Contents/Resources")

install(CODE "
    set(_app \"\$ENV{DESTDIR}\${CMAKE_INSTALL_PREFIX}/${CMAKE_PROJECT_NAME}.app\")
    include(BundleUtilities)
    set(BU_CHMOD_BUNDLE_ITEMS TRUE)

    function(gp_resolve_item_override context item exepath dirs resolved_item_var resolved_var)
        if(\"\${item}\" MATCHES \"^@rpath/(.+)$\")
            set(_embedded_item \"\${_app}/Contents/Frameworks/\${CMAKE_MATCH_1}\")
            if(EXISTS \"\${_embedded_item}\")
                set(\${resolved_item_var} \"\${_embedded_item}\" PARENT_SCOPE)
                set(\${resolved_var} TRUE PARENT_SCOPE)
            endif()
        endif()
    endfunction()

    fixup_bundle(\"\${_app}\" \"\" \"\")
    execute_process(COMMAND /usr/bin/xattr -rc \"\${_app}\" COMMAND_ERROR_IS_FATAL ANY)
")
