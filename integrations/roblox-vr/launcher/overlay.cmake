# Included after project() by upstream Mocktail, without modifying its pinned checkout.
set(SNAILXR_ROBLOX_OVERLAY_DIR "${CMAKE_CURRENT_LIST_DIR}")
include("${SNAILXR_ROBLOX_OVERLAY_DIR}/tuning-overlay.cmake")
enable_testing()

function(snailxr_roblox_overlay)
  if(NOT TARGET mocktail OR NOT TARGET mocktail_vr)
    message(FATAL_ERROR "Pinned upstream launcher targets changed")
  endif()
  target_link_libraries(mocktail_window PRIVATE nlohmann_json::nlohmann_json)

  # Build the XR backend, but require --vr to activate it. Canary is desktop-only.
  foreach(scope IN ITEMS COMPILE_DEFINITIONS INTERFACE_COMPILE_DEFINITIONS)
    get_target_property(definitions mocktail_runtime ${scope})
    if(definitions)
      list(FILTER definitions EXCLUDE REGEX "^MOCKTAIL_VR_DEFAULT_ENABLED=")
      list(APPEND definitions MOCKTAIL_VR_DEFAULT_ENABLED=0)
      set_property(TARGET mocktail_runtime PROPERTY ${scope} "${definitions}")
    endif()
  endforeach()

  add_executable(snailxr-roblox-canary "${SNAILXR_ROBLOX_OVERLAY_DIR}/canary.cpp")
  target_link_libraries(snailxr-roblox-canary PRIVATE Mocktail::Update)
  mocktail_apply_compile_options(snailxr-roblox-canary)

  add_executable(snailxr-roblox-import "${SNAILXR_ROBLOX_OVERLAY_DIR}/import.cpp")
  target_link_libraries(snailxr-roblox-import PRIVATE Mocktail::Update)
  mocktail_apply_compile_options(snailxr-roblox-import)

  # Upstream's canary uses an environment allowlist. Explicitly disable VR there.
  file(READ "${CMAKE_SOURCE_DIR}/src/update/readiness_canary.cc" canary_source)
  set(canary_anchor "\"MOCKTAIL_ISOLATED_CANARY=1\",")
  string(FIND "${canary_source}" "${canary_anchor}" canary_position)
  if(canary_position EQUAL -1)
    message(FATAL_ERROR "Pinned upstream canary environment anchor missing")
  endif()
  string(REPLACE "${canary_anchor}" "${canary_anchor}\n                         \"MOCKTAIL_VR_ENABLED=0\","
    canary_source "${canary_source}")
  file(MAKE_DIRECTORY "${CMAKE_BINARY_DIR}/snailxr-overlay")
  set(canary_generated "${CMAKE_BINARY_DIR}/snailxr-overlay/readiness_canary.cc")
  file(WRITE "${canary_generated}" "${canary_source}")
  get_target_property(update_sources mocktail_update SOURCES)
  list(REMOVE_ITEM update_sources src/update/readiness_canary.cc)
  list(APPEND update_sources "${canary_generated}")
  set_property(TARGET mocktail_update PROPERTY SOURCES "${update_sources}")

  snailxr_roblox_tuning_overlay()

  file(READ "${CMAKE_SOURCE_DIR}/src/vr/roblox_vr_device_bridge.cc" source)
  snailxr_roblox_bridge_tuning(source)
  snailxr_generated_source(mocktail_vr src/vr/roblox_vr_device_bridge.cc "${source}")
endfunction()

cmake_language(DEFER CALL snailxr_roblox_overlay)
