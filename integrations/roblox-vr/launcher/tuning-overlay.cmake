function(snailxr_replace_once variable anchor replacement)
  string(FIND "${${variable}}" "${anchor}" position)
  if(position EQUAL -1)
    message(FATAL_ERROR "Pinned tuning anchor missing: ${anchor}")
  endif()
  string(REPLACE "${anchor}" "" removed "${${variable}}")
  string(LENGTH "${${variable}}" before)
  string(LENGTH "${removed}" after)
  string(LENGTH "${anchor}" size)
  math(EXPR count "(${before} - ${after}) / ${size}")
  if(NOT count EQUAL 1)
    message(FATAL_ERROR "Pinned tuning anchor is ambiguous: ${anchor}")
  endif()
  string(REPLACE "${anchor}" "${replacement}" result "${${variable}}")
  set(${variable} "${result}" PARENT_SCOPE)
endfunction()

function(snailxr_generated_source target original source)
  get_target_property(sources ${target} SOURCES)
  list(REMOVE_ITEM sources "${original}" "${CMAKE_SOURCE_DIR}/${original}")
  get_filename_component(name "${original}" NAME)
  set(path "${CMAKE_BINARY_DIR}/snailxr-overlay/${name}")
  file(WRITE "${path}" "${source}")
  list(APPEND sources "${path}")
  set_property(TARGET ${target} PROPERTY SOURCES "${sources}")
endfunction()

function(snailxr_roblox_tuning_overlay)
  add_library(snailxr_roblox_tuning STATIC
    "${SNAILXR_ROBLOX_OVERLAY_DIR}/home_view.cpp"
    "${SNAILXR_ROBLOX_OVERLAY_DIR}/render_tuning.cpp"
    "${SNAILXR_ROBLOX_OVERLAY_DIR}/text_input_ipc.cpp")
  target_include_directories(snailxr_roblox_tuning PUBLIC
    "${SNAILXR_ROBLOX_OVERLAY_DIR}" "${CMAKE_SOURCE_DIR}/include")
  mocktail_apply_compile_options(snailxr_roblox_tuning)
  foreach(target IN ITEMS mocktail_vr mocktail_runtime mocktail_experience_runtime mocktail_legacy_runtime)
    target_link_libraries(${target} PRIVATE snailxr_roblox_tuning)
  endforeach()

  file(READ "${CMAKE_SOURCE_DIR}/src/runtime/roblox_experience_composition.cc" source)
  snailxr_replace_once(source
    "return status.ok() ? DrainExternalLaunchRequests() : status;"
    "if (status.ok()) snailxr::roblox::SetHomeActive(true);
  return status.ok() ? DrainExternalLaunchRequests() : status;")
  snailxr_replace_once(source
    "  if (presence_observer_.valid()) {"
    "  snailxr::roblox::SetHomeActive(phase == RobloxExperiencePresencePhase::kBrowsing);
  if (presence_observer_.valid()) {")
  snailxr_replace_once(source
    "Status RobloxExperienceComposition::Shutdown() {"
    "Status RobloxExperienceComposition::Shutdown() {
  snailxr::roblox::SetHomeActive(false);")
  snailxr_generated_source(mocktail_experience_runtime
    src/runtime/roblox_experience_composition.cc "#include \"home_view.h\"\n${source}")

  file(READ "${CMAKE_SOURCE_DIR}/src/runtime/performance_policy.cc" source)
  snailxr_replace_once(source
    "    overrides[\"FFlagDebugDisableDRS\"] = \"True\";"
    "    overrides[\"FFlagDebugDisableDRS\"] = \"True\";
    const char* preset = std::getenv(\"SNAILXR_ROBLOX_VR_QUALITY\");
    const auto tuning = snailxr::roblox::Tuning(preset ? preset : \"legacy\");
    if (!tuning.valid) {
      if (error) *error = \"Unknown VR quality preset\";
      return false;
    }
    if (!tuning.legacy) {
      overrides[\"FIntDebugForceMSAASamples\"] = std::to_string(tuning.msaa);
      overrides[\"FIntRenderTextureMipBias\"] = \"0\";
      overrides[\"FFlagRenderEnableLowEndLOD\"] = tuning.low_lod ? \"True\" : \"False\";
      overrides[\"FIntRenderTextureTotalBudgetMB\"] = std::to_string(tuning.texture_budget_mb);
    }")
  snailxr_replace_once(source
    "  overrides[\"FFlagDebugUseWebRtcAudioDevices\"] = \"False\";"
    "  const char* webrtc_audio = std::getenv(\"SNAILXR_ROBLOX_WEBRTC_AUDIO\");
  overrides[\"FFlagDebugUseWebRtcAudioDevices\"] =
      (webrtc_audio != nullptr && std::strcmp(webrtc_audio, \"1\") == 0) ? \"True\" : \"False\";")
  snailxr_generated_source(mocktail_runtime src/runtime/performance_policy.cc
    "#include \"render_tuning.h\"\n#include <cstring>\n${source}")

  # Audio input bridge: add verified Build 3222 FMOD capture profile and log
  # input routes + native capture Format/Start diagnostics.
  file(READ "${CMAKE_SOURCE_DIR}/src/audio/roblox_output_device_bridge.cc" audio_bridge_source)
  snailxr_replace_once(audio_bridge_source
    "      {\"5f0704edd9064f566ee3d6df2bd2fabbcc709f03\",
       0x6cd3ce0,
       2,
       {4, 13, 14, 15, 16, 17},
       {0x320c630, 0x320bcf6, 0x320d4b4, 0x320dd94, 0x320b844, 0x320e49a}},"
    "      {\"5f0704edd9064f566ee3d6df2bd2fabbcc709f03\",
       0x6cd3ce0,
       2,
       {4, 13, 14, 15, 16, 17},
       {0x320c630, 0x320bcf6, 0x320d4b4, 0x320dd94, 0x320b844, 0x320e49a}},
      {\"a67a91ef96c700c0730acd36a250c2f93cfafbc1\",
       0x6e3d1d0,
       2,
       {4, 13, 14, 15, 16, 17},
       {0x2ee484a, 0x2ee3f10, 0x2ee56ce, 0x2ee5d56, 0x2ee3c18, 0x2ee602c}},")
  snailxr_replace_once(audio_bridge_source
    "  if (profile_.has_input_devices()) {
    std::fprintf(stderr,
                 \"  [audio-menu] exposed %zu host input routes; selected=%s\\n\",
                 input_devices_.size(),
                 input_devices_.empty()
                     ? \"disabled\"
                     : input_devices_[selected_input_index_].name.c_str());
  }"
    "  if (profile_.has_input_devices()) {
    std::fprintf(stderr,
                 \"  [audio-menu] exposed %zu host input routes; selected=%s\\n\",
                 input_devices_.size(),
                 input_devices_.empty()
                     ? \"disabled\"
                     : input_devices_[selected_input_index_].name.c_str());
    for (const MenuDevice& device : input_devices_) {
      std::fprintf(stderr, \"    [audio-menu][in] %s\\n\", device.name.c_str());
    }
  }")
  snailxr_generated_source(mocktail_roblox_output_device_runtime
    src/audio/roblox_output_device_bridge.cc "${audio_bridge_source}")

  file(READ "${CMAKE_SOURCE_DIR}/src/audio/native_input_capture.h" native_capture_header)
  snailxr_replace_once(native_capture_header
    "  static NativeOptionalFormat Format(void*) {
    auto capture =
        std::atomic_load_explicit(&g_native_capture, std::memory_order_acquire);
    if (!capture) return {};
    std::lock_guard lock(capture->mutex_);
    return {{}, capture->enabled_ && !capture->closed_ ? 1ULL : 0ULL};
  }"
    "  static NativeOptionalFormat Format(void*) {
    auto capture =
        std::atomic_load_explicit(&g_native_capture, std::memory_order_acquire);
    if (!capture) return {};
    std::lock_guard lock(capture->mutex_);
    const bool ok = capture->enabled_ && !capture->closed_;
    if (!capture->format_logged_) {
      capture->format_logged_ = true;
      std::fprintf(stderr, \"  [audio-input] Format() queried enabled=%d closed=%d\\n\",
                   capture->enabled_ ? 1 : 0, capture->closed_ ? 1 : 0);
    }
    return {{}, ok ? 1ULL : 0ULL};
  }")
  snailxr_replace_once(native_capture_header
    "    if (closed_ || !enabled_ || !self || !sink || !sink->object || !sink->owner)
      return false;
    if (!IsGuestVtable(sink->object, 3, {2}) ||
        !IsGuestVtable(sink->owner, 5, {2, 4})) {
      std::fprintf(stderr, \"  [audio-input] unsupported native PCM sink ABI\\n\");
      return false;
    }"
    "    if (closed_ || !enabled_ || !self || !sink || !sink->object || !sink->owner) {
      std::fprintf(stderr,
                   \"  [audio-input] StartSink rejected closed=%d enabled=%d self=%p sink=%p obj=%p owner=%p\\n\",
                   closed_ ? 1 : 0, enabled_ ? 1 : 0, self,
                   static_cast<void*>(sink), sink ? sink->object : nullptr,
                   sink ? sink->owner : nullptr);
      return false;
    }
    const bool obj_ok = IsGuestVtable(sink->object, 3, {2});
    const bool owner_ok = IsGuestVtable(sink->owner, 5, {2, 4});
    if (!obj_ok || !owner_ok) {
      std::fprintf(stderr, \"  [audio-input] unsupported native PCM sink ABI obj_ok=%d owner_ok=%d\\n\",
                   obj_ok ? 1 : 0, owner_ok ? 1 : 0);
      return false;
    }")
  snailxr_replace_once(native_capture_header
    "  bool enabled_;
  bool closed_ = false;"
    "  bool enabled_;
  bool closed_ = false;
  bool format_logged_ = false;")
  file(MAKE_DIRECTORY "${CMAKE_BINARY_DIR}/snailxr-overlay/audio")
  file(WRITE "${CMAKE_BINARY_DIR}/snailxr-overlay/audio/native_input_capture.h" "${native_capture_header}")
  target_include_directories(mocktail_roblox_output_device_runtime BEFORE PRIVATE
    "${CMAKE_BINARY_DIR}/snailxr-overlay")

  file(READ "${CMAKE_SOURCE_DIR}/src/vr/openxr_backend.cc" source)
  snailxr_replace_once(source
    "    xr_eye_height_[1] = config_views[1].recommendedImageRectHeight;"
    "    xr_eye_height_[1] = config_views[1].recommendedImageRectHeight;
    const char* preset = std::getenv(\"SNAILXR_ROBLOX_VR_QUALITY\");
    const auto tuning = snailxr::roblox::Tuning(preset ? preset : \"legacy\");
    Require(tuning.valid, \"Unknown VR quality preset\");
    const auto extent = snailxr::roblox::TunedEyeExtent(tuning,
        std::max(xr_eye_width_[0], xr_eye_width_[1]),
        std::max(xr_eye_height_[0], xr_eye_height_[1]),
        std::min(config_views[0].maxImageRectWidth, config_views[1].maxImageRectWidth),
        std::min(config_views[0].maxImageRectHeight, config_views[1].maxImageRectHeight));
    for (int eye = 0; eye < 2; ++eye) {
      xr_eye_width_[eye] = extent.width;
      xr_eye_height_[eye] = extent.height;
    }
    Log(\"  [vr-quality] preset=%s scale=%.2f msaa=%d eye=%ux%u\\n\",
        preset ? preset : \"legacy\", extent.scale, tuning.msaa, extent.width, extent.height);")
  # Poll once per frame cycle (throttled inside) for a new recommended size,
  # and forward OpenXR reference-space resets (including Space Drag double-tap)
  # to HomeView so Home recenters together with Space Drag.
  snailxr_replace_once(source
    "      if (affects_us) HandleReferenceSpaceChange(change.changeTime);"
    "      if (affects_us) {
        HandleReferenceSpaceChange(change.changeTime);
        snailxr::roblox::NotifyHomeResetRequested();
      }")
  snailxr_replace_once(source
    "  SyncControllersLocked(predicted_display_time);
}"
    "  SyncControllersLocked(predicted_display_time);
  OpenXrBackendTestAccess::PollEyeExtent(*this);
}")
  snailxr_generated_source(mocktail_vr src/vr/openxr_backend.cc
    "#include \"render_tuning.h\"\n#include \"eye_resize.h\"\n#include \"home_view.h\"\n${source}\n#include \"eye_resize_backend.inc\"\n")
  set_source_files_properties("${CMAKE_BINARY_DIR}/snailxr-overlay/openxr_backend.cc"
    PROPERTIES COMPILE_DEFINITIONS "XR_USE_GRAPHICS_API_OPENGL_ES;XR_USE_PLATFORM_EGL"
    COMPILE_OPTIONS "-fexceptions")

  # Restore OpenXR-standard identity action space poses in xr_actions.cc so
  # SnailXR's already-calibrated Touch Plus grip/aim poses are not double-rotated.
  file(READ "${CMAKE_SOURCE_DIR}/src/vr/xr_actions.cc" xr_actions_source)
  snailxr_replace_once(xr_actions_source
    "      space_info.poseInActionSpace.orientation = {-0.5f, 0.0f, 0.0f, 0.8660254f};
      space_info.poseInActionSpace.position =
          hand == 0 ? XrVector3f{0.01f, -0.01f, -0.06f}
                    : XrVector3f{-0.01f, -0.01f, -0.06f};"
    "      space_info.poseInActionSpace.orientation = {0.0f, 0.0f, 0.0f, 1.0f};
      space_info.poseInActionSpace.position = {0.0f, 0.0f, 0.0f};")
  snailxr_replace_once(xr_actions_source
    "      space_info.poseInActionSpace.orientation =
          hand == 0
              ? XrQuaternionf{-0.1716085f, 0.0143007f, -0.1040051f, 0.9795555f}
              : XrQuaternionf{-0.1716085f, -0.0143007f, 0.1040051f, 0.9795555f};
      space_info.poseInActionSpace.position = {0.0f, 0.0f, 0.0f};"
    "      space_info.poseInActionSpace.orientation = {0.0f, 0.0f, 0.0f, 1.0f};
      space_info.poseInActionSpace.position = {0.0f, 0.0f, 0.0f};")
  snailxr_generated_source(mocktail_vr src/vr/xr_actions.cc "${xr_actions_source}")
  set_source_files_properties("${CMAKE_BINARY_DIR}/snailxr-overlay/xr_actions.cc"
    PROPERTIES COMPILE_OPTIONS "-fexceptions")

  # Headless Vulkan surface for VR mode without --mirror: avoids mapping an
  # unused black window on Wayland/X11 when VK_EXT_headless_surface is available.
  file(READ "${CMAKE_SOURCE_DIR}/src/graphics/sdl_vulkan_wsi.cc" wsi_source)
  snailxr_replace_once(wsi_source
    "Status SdlVulkanError(const char* operation) {"
    "bool g_headless_vr_surface_active = false;

bool HeadlessVrSurfaceRequested() {
  const char* vr = std::getenv(\"MOCKTAIL_VR_ENABLED\");
  const char* mirror = std::getenv(\"MOCKTAIL_VR_DESKTOP_MIRROR\");
  const char* opt = std::getenv(\"SNAILXR_ROBLOX_HEADLESS_SURFACE\");
  return vr != nullptr && std::strcmp(vr, \"1\") == 0 &&
         mirror != nullptr && std::strcmp(mirror, \"0\") == 0 &&
         (opt == nullptr || std::strcmp(opt, \"0\") != 0);
}

bool HostSupportsHeadlessSurface() {
  auto get_proc = reinterpret_cast<PFN_vkGetInstanceProcAddr>(
      SDL_Vulkan_GetVkGetInstanceProcAddr());
  if (get_proc == nullptr) {
    return false;
  }
  auto enumerate = reinterpret_cast<PFN_vkEnumerateInstanceExtensionProperties>(
      get_proc(VK_NULL_HANDLE, \"vkEnumerateInstanceExtensionProperties\"));
  if (enumerate == nullptr) {
    return false;
  }
  std::uint32_t count = 0;
  if (enumerate(nullptr, &count, nullptr) != VK_SUCCESS || count == 0) {
    return false;
  }
  std::vector<VkExtensionProperties> props(count);
  if (enumerate(nullptr, &count, props.data()) != VK_SUCCESS) {
    return false;
  }
  bool has_surface = false;
  bool has_headless = false;
  for (const auto& prop : props) {
    if (std::strcmp(prop.extensionName, VK_KHR_SURFACE_EXTENSION_NAME) == 0) {
      has_surface = true;
    } else if (std::strcmp(prop.extensionName, VK_EXT_HEADLESS_SURFACE_EXTENSION_NAME) == 0) {
      has_headless = true;
    }
  }
  return has_surface && has_headless;
}

Status SdlVulkanError(const char* operation) {")
  snailxr_replace_once(wsi_source
    "  required_instance_extensions_.clear();
  required_instance_extensions_.reserve(extension_count);
  for (Uint32 i = 0; i < extension_count; ++i) {
    if (extensions[i] == nullptr || extensions[i][0] == '\\0') {
      SDL_Vulkan_UnloadLibrary();
      required_instance_extensions_.clear();
      return Status::Error(StatusCode::kPlatformError,
                           \"SDL returned an empty Vulkan WSI extension\");
    }
    required_instance_extensions_.emplace_back(extensions[i]);
  }"
    "  required_instance_extensions_.clear();
  g_headless_vr_surface_active = false;
  if (HeadlessVrSurfaceRequested() && HostSupportsHeadlessSurface()) {
    required_instance_extensions_.emplace_back(VK_KHR_SURFACE_EXTENSION_NAME);
    required_instance_extensions_.emplace_back(VK_EXT_HEADLESS_SURFACE_EXTENSION_NAME);
    g_headless_vr_surface_active = true;
    std::fprintf(stderr,
                 \"  [vulkan] VR headless surface armed (VK_EXT_headless_surface); desktop window hidden\\n\");
  } else {
    required_instance_extensions_.reserve(extension_count);
    for (Uint32 i = 0; i < extension_count; ++i) {
      if (extensions[i] == nullptr || extensions[i][0] == '\\0') {
        SDL_Vulkan_UnloadLibrary();
        required_instance_extensions_.clear();
        return Status::Error(StatusCode::kPlatformError,
                             \"SDL returned an empty Vulkan WSI extension\");
      }
      required_instance_extensions_.emplace_back(extensions[i]);
    }
  }")
  snailxr_replace_once(wsi_source
    "  if (!SDL_Vulkan_CreateSurface(static_cast<SDL_Window*>(sdl_window_), instance,
                                allocator, surface)) {
    return SdlVulkanError(\"SDL_Vulkan_CreateSurface\");
  }"
    "  if (g_headless_vr_surface_active) {
    auto get_proc = reinterpret_cast<PFN_vkGetInstanceProcAddr>(
        SDL_Vulkan_GetVkGetInstanceProcAddr());
    auto create_headless = get_proc != nullptr
        ? reinterpret_cast<PFN_vkCreateHeadlessSurfaceEXT>(
              get_proc(instance, \"vkCreateHeadlessSurfaceEXT\"))
        : nullptr;
    if (create_headless == nullptr) {
      return Status::Error(StatusCode::kPlatformError,
                           \"vkCreateHeadlessSurfaceEXT unavailable\");
    }
    VkHeadlessSurfaceCreateInfoEXT info{};
    info.sType = VK_STRUCTURE_TYPE_HEADLESS_SURFACE_CREATE_INFO_EXT;
    const VkResult res = create_headless(instance, &info, allocator, surface);
    if (res != VK_SUCCESS) {
      return Status::Error(StatusCode::kPlatformError,
                           \"vkCreateHeadlessSurfaceEXT failed\");
    }
    return Status::Ok();
  }
  if (!SDL_Vulkan_CreateSurface(static_cast<SDL_Window*>(sdl_window_), instance,
                                allocator, surface)) {
    return SdlVulkanError(\"SDL_Vulkan_CreateSurface\");
  }")
  snailxr_replace_once(wsi_source
    "  SDL_Vulkan_DestroySurface(instance, surface, allocator);"
    "  if (g_headless_vr_surface_active) {
    auto get_proc = reinterpret_cast<PFN_vkGetInstanceProcAddr>(
        SDL_Vulkan_GetVkGetInstanceProcAddr());
    auto destroy_surface = get_proc != nullptr
        ? reinterpret_cast<PFN_vkDestroySurfaceKHR>(
              get_proc(instance, \"vkDestroySurfaceKHR\"))
        : nullptr;
    if (destroy_surface != nullptr) {
      destroy_surface(instance, surface, allocator);
    }
    return;
  }
  SDL_Vulkan_DestroySurface(instance, surface, allocator);")
  snailxr_generated_source(mocktail_sdl_vulkan_wsi src/graphics/sdl_vulkan_wsi.cc
    "#include <cstdio>\n#include <cstdlib>\n#include <cstring>\n#include <vector>\n${wsi_source}")

  # Window & decoupled virtual UI viewport:
  # - In VR mode without --mirror (and when VK_EXT_headless_surface is present),
  #   keep the SDL desktop window permanently hidden (zero black floating box).
  # - Decouple Roblox's internal UI/HUD viewport (SNAILXR_ROBLOX_UI_SIZE, default
  #   1920x1080, and SNAILXR_ROBLOX_UI_SCALE) from the desktop window & monitor.
  file(READ "${CMAKE_SOURCE_DIR}/src/window/window.cc" window_source)
  snailxr_replace_once(window_source
    "void ApplyMinimumWindowSize(SDL_Window* window) {
  if (window == nullptr) {
    return;
  }"
    "bool ParseVirtualUiViewport(int* out_width, int* out_height, float* out_scale) {
  int w = 0;
  int h = 0;
  const char* spec = std::getenv(\"SNAILXR_ROBLOX_UI_SIZE\");
  if (spec == nullptr || std::sscanf(spec, \"%dx%d\", &w, &h) != 2 ||
      w < 640 || w > 4096 || h < 360 || h > 4096) {
    return false;
  }
  float scale = 1.0f;
  const char* scale_spec = std::getenv(\"SNAILXR_ROBLOX_UI_SCALE\");
  if (scale_spec != nullptr && scale_spec[0] != '\\0') {
    char* end = nullptr;
    const float parsed = std::strtof(scale_spec, &end);
    if (end != scale_spec && *end == '\\0' && std::isfinite(parsed)) {
      scale = std::clamp(parsed, 0.5f, 3.0f);
    }
  }
  if (out_width != nullptr) *out_width = w;
  if (out_height != nullptr) *out_height = h;
  if (out_scale != nullptr) *out_scale = scale;
  return true;
}

bool HideVrDesktopWindow() {
  static const bool hide = []() {
    const char* vr = std::getenv(\"MOCKTAIL_VR_ENABLED\");
    const char* mirror = std::getenv(\"MOCKTAIL_VR_DESKTOP_MIRROR\");
    const char* opt = std::getenv(\"SNAILXR_ROBLOX_HIDE_WINDOW\");
    if (vr == nullptr || std::strcmp(vr, \"1\") != 0 ||
        mirror == nullptr || std::strcmp(mirror, \"0\") != 0 ||
        (opt != nullptr && std::strcmp(opt, \"0\") == 0)) {
      return false;
    }
    if (!SDL_Vulkan_LoadLibrary(nullptr)) {
      return false;
    }
    bool supported = false;
    using EnumExtFn = int (*)(const char*, uint32_t*, void*);
    auto get_proc = reinterpret_cast<void* (*)(void*, const char*)>(
        SDL_Vulkan_GetVkGetInstanceProcAddr());
    if (get_proc != nullptr) {
      auto enumerate = reinterpret_cast<EnumExtFn>(
          get_proc(nullptr, \"vkEnumerateInstanceExtensionProperties\"));
      uint32_t count = 0;
      if (enumerate != nullptr && enumerate(nullptr, &count, nullptr) == 0 && count > 0) {
        // VkExtensionProperties is char[256] + uint32_t (260 bytes).
        struct RawExtProp { char name[256]; uint32_t spec; };
        std::vector<RawExtProp> props(count);
        if (enumerate(nullptr, &count, props.data()) == 0) {
          bool has_surface = false;
          bool has_headless = false;
          for (const auto& p : props) {
            if (std::strcmp(p.name, \"VK_KHR_surface\") == 0) has_surface = true;
            if (std::strcmp(p.name, \"VK_EXT_headless_surface\") == 0) has_headless = true;
          }
          supported = has_surface && has_headless;
        }
      }
    }
    SDL_Vulkan_UnloadLibrary();
    return supported;
  }();
  return hide;
}

void ApplyMinimumWindowSize(SDL_Window* window) {
  if (window == nullptr) {
    return;
  }
  if (HideVrDesktopWindow()) {
    return;
  }
  int fixed_width = 0;
  int fixed_height = 0;
  const char* fixed = std::getenv(\"SNAILXR_ROBLOX_WINDOW\");
  if (fixed && std::sscanf(fixed, \"%dx%d\", &fixed_width, &fixed_height) == 2 &&
      fixed_width >= 640 && fixed_height >= 360) {
    // Equal minimum and maximum also makes tiling compositors float it.
    SDL_SetWindowResizable(window, false);
    SDL_SetWindowMinimumSize(window, fixed_width, fixed_height);
    SDL_SetWindowMaximumSize(window, fixed_width, fixed_height);
    SDL_SetWindowSize(window, fixed_width, fixed_height);
    std::fprintf(stderr, \"  [window] fixed size %dx%d\\n\", fixed_width, fixed_height);
    return;
  }")
  snailxr_replace_once(window_source
    "    if (presentation.fullscreen_at_creation) {
      window_flags |= SDL_WINDOW_FULLSCREEN;
    }
    if (!ShouldShowWindowImmediately()) {
      window_flags |= SDL_WINDOW_HIDDEN;
    }"
    "    if (HideVrDesktopWindow()) {
      window_flags |= SDL_WINDOW_HIDDEN;
    } else {
      if (presentation.fullscreen_at_creation) {
        window_flags |= SDL_WINDOW_FULLSCREEN;
      }
      if (!ShouldShowWindowImmediately()) {
        window_flags |= SDL_WINDOW_HIDDEN;
      }
    }")
  snailxr_replace_once(window_source
    "    if (!SDL_ShowWindow(g_state.sdl_window)) {
      fprintf(stderr, \"  [window] SDL_ShowWindow failed: %s\\n\", SDL_GetError());
      SDL_DestroyWindow(g_state.sdl_window);
      g_state.sdl_window = nullptr;
      SDL_Quit();
      g_state.direct_vulkan = false;
      g_state.initialised = false;
      return false;
    }
    const char* active_video_driver = SDL_GetCurrentVideoDriver();
    if (DirectVulkanWindowRequiresInitialSync(
            active_video_driver != nullptr ? active_video_driver : \"\") &&
        !SDL_SyncWindow(g_state.sdl_window)) {
      fprintf(stderr,
              \"  [window] SDL_SyncWindow timed out waiting for the initial \"
              \"Wayland configure\\n\");
      SDL_DestroyWindow(g_state.sdl_window);
      g_state.sdl_window = nullptr;
      SDL_Quit();
      g_state.direct_vulkan = false;
      g_state.initialised = false;
      return false;
    }
    int pixel_width = 0;
    int pixel_height = 0;
    SDL_GetWindowSizeInPixels(g_state.sdl_window, &pixel_width, &pixel_height);
    g_state.visible = true;
    fprintf(stderr,
            \"  [window] direct Vulkan window mapped for WSI configure \"
            \"(%dx%d pixels)\\n\",
            pixel_width, pixel_height);"
    "    if (HideVrDesktopWindow()) {
      int ui_w = width;
      int ui_h = height;
      float ui_scale = 1.0f;
      (void)ParseVirtualUiViewport(&ui_w, &ui_h, &ui_scale);
      g_state.width = ui_w;
      g_state.height = ui_h;
      g_state.visible = false;
      fprintf(stderr,
              \"  [window] VR headless mode: desktop window hidden (virtual UI %dx%d scale=%.2f)\\n\",
              ui_w, ui_h, static_cast<double>(ui_scale));
    } else {
      if (!SDL_ShowWindow(g_state.sdl_window)) {
        fprintf(stderr, \"  [window] SDL_ShowWindow failed: %s\\n\", SDL_GetError());
        SDL_DestroyWindow(g_state.sdl_window);
        g_state.sdl_window = nullptr;
        SDL_Quit();
        g_state.direct_vulkan = false;
        g_state.initialised = false;
        return false;
      }
      const char* active_video_driver = SDL_GetCurrentVideoDriver();
      if (DirectVulkanWindowRequiresInitialSync(
              active_video_driver != nullptr ? active_video_driver : \"\") &&
          !SDL_SyncWindow(g_state.sdl_window)) {
        fprintf(stderr,
                \"  [window] SDL_SyncWindow timed out waiting for the initial \"
                \"Wayland configure\\n\");
        SDL_DestroyWindow(g_state.sdl_window);
        g_state.sdl_window = nullptr;
        SDL_Quit();
        g_state.direct_vulkan = false;
        g_state.initialised = false;
        return false;
      }
      int pixel_width = 0;
      int pixel_height = 0;
      SDL_GetWindowSizeInPixels(g_state.sdl_window, &pixel_width, &pixel_height);
      g_state.visible = true;
      fprintf(stderr,
              \"  [window] direct Vulkan window mapped for WSI configure \"
              \"(%dx%d pixels)\\n\",
              pixel_width, pixel_height);
    }")
  snailxr_replace_once(window_source
    "  int pixel_width = 0;
  int pixel_height = 0;
  SDL_GetWindowSizeInPixels(g_state.sdl_window, &pixel_width, &pixel_height);
  if (pixel_width <= 0 || pixel_height <= 0 ||
      g_state.native_window == nullptr) {"
    "  int pixel_width = 0;
  int pixel_height = 0;
  float lifecycle_dpi_scale = QueryWindowDpiScale();
  if (HideVrDesktopWindow() &&
      ParseVirtualUiViewport(&pixel_width, &pixel_height, &lifecycle_dpi_scale)) {
    // Headless VR surface uses decoupled virtual UI dimensions.
  } else {
    SDL_GetWindowSizeInPixels(g_state.sdl_window, &pixel_width, &pixel_height);
  }
  if (pixel_width <= 0 || pixel_height <= 0 ||
      g_state.native_window == nullptr) {")
  snailxr_replace_once(window_source
    "  const Status surface_status = g_window_surface_lifecycle.Activate(
      reinterpret_cast<uintptr_t>(g_state.native_window),
      static_cast<uint32_t>(pixel_width), static_cast<uint32_t>(pixel_height),
      QueryWindowDpiScale());"
    "  const Status surface_status = g_window_surface_lifecycle.Activate(
      reinterpret_cast<uintptr_t>(g_state.native_window),
      static_cast<uint32_t>(pixel_width), static_cast<uint32_t>(pixel_height),
      lifecycle_dpi_scale);")
  snailxr_replace_once(window_source
    "WindowViewportSnapshot GetWindowViewportSnapshot() {
  WindowViewportSnapshot snapshot;
  if (g_state.sdl_window == nullptr) {
    return snapshot;
  }
  SDL_GetWindowSize(g_state.sdl_window, &snapshot.logical_width,
                    &snapshot.logical_height);
  SDL_GetWindowSizeInPixels(g_state.sdl_window, &snapshot.pixel_width,
                            &snapshot.pixel_height);
  snapshot.dpi_scale = QueryWindowDpiScale();
  return snapshot;
}"
    "WindowViewportSnapshot GetWindowViewportSnapshot() {
  WindowViewportSnapshot snapshot;
  if (g_state.sdl_window == nullptr) {
    return snapshot;
  }
  int ui_w = 0;
  int ui_h = 0;
  float ui_scale = 1.0f;
  if (ParseVirtualUiViewport(&ui_w, &ui_h, &ui_scale)) {
    snapshot.logical_width = ui_w;
    snapshot.logical_height = ui_h;
    snapshot.pixel_width = ui_w;
    snapshot.pixel_height = ui_h;
    snapshot.dpi_scale = ui_scale;
    return snapshot;
  }
  SDL_GetWindowSize(g_state.sdl_window, &snapshot.logical_width,
                    &snapshot.logical_height);
  SDL_GetWindowSizeInPixels(g_state.sdl_window, &snapshot.pixel_width,
                            &snapshot.pixel_height);
  snapshot.dpi_scale = QueryWindowDpiScale();
  return snapshot;
}")
  snailxr_replace_once(window_source
    "void ShowIfHidden() {
  if (!g_state.initialised || !g_state.sdl_window || g_state.visible ||
      IsDisabledEnv(\"MOCKTAIL_SHOW_WINDOW_ON_FIRST_SWAP\")) {
    return;
  }"
    "void ShowIfHidden() {
  if (!g_state.initialised || !g_state.sdl_window || g_state.visible ||
      HideVrDesktopWindow() ||
      IsDisabledEnv(\"MOCKTAIL_SHOW_WINDOW_ON_FIRST_SWAP\")) {
    return;
  }")
  snailxr_replace_once(window_source
    "    if (is_window_event && g_window_surface_lifecycle.active()) {
      int pixel_width = 0;
      int pixel_height = 0;
      SDL_GetWindowSizeInPixels(g_state.sdl_window, &pixel_width,
                                &pixel_height);"
    "    if (is_window_event && g_window_surface_lifecycle.active() && !HideVrDesktopWindow()) {
      int pixel_width = 0;
      int pixel_height = 0;
      SDL_GetWindowSizeInPixels(g_state.sdl_window, &pixel_width,
                                &pixel_height);")
  snailxr_generated_source(mocktail_window src/window/window.cc
    "#include <cmath>\n${window_source}")
  target_include_directories(mocktail_window PRIVATE "${CMAKE_SOURCE_DIR}/src")

  # Decouple Roblox DisplayMetrics / PlatformParams DPI and virtual display size
  # from the host desktop monitor in VR mode.
  file(READ "${CMAKE_SOURCE_DIR}/src/legacy/legacy_runtime.cc" legacy_source)
  snailxr_replace_once(legacy_source
    "mocktail::runtime::DisplaySize HostWindowPixelSize() {"
    "float SnailXrUiScale() {
  const char* raw = std::getenv(\"SNAILXR_ROBLOX_UI_SCALE\");
  if (raw == nullptr || raw[0] == '\\0') {
    return 1.0f;
  }
  char* end = nullptr;
  const float parsed = std::strtof(raw, &end);
  if (end == raw || *end != '\\0' || !std::isfinite(parsed)) {
    return 1.0f;
  }
  return std::clamp(parsed, 0.5f, 3.0f);
}

int SnailXrUiDensityDpi() {
  return static_cast<int>(std::lround(160.0f * SnailXrUiScale()));
}

mocktail::runtime::DisplaySize HostWindowPixelSize() {")
  snailxr_replace_once(legacy_source
    "  SetIntField(env, params, \"screenWidth\", init_display.width);
  SetIntField(env, params, \"screenHeight\", init_display.height);
  SetIntField(env, params, \"densityDpi\", 160);"
    "  SetIntField(env, params, \"screenWidth\", init_display.width);
  SetIntField(env, params, \"screenHeight\", init_display.height);
  SetIntField(env, params, \"densityDpi\", SnailXrUiDensityDpi());")
  snailxr_replace_once(legacy_source
    "  SetIntField(env, params, \"screenWidth\", platform_display.width);
  SetIntField(env, params, \"screenHeight\", platform_display.height);
  SetIntField(env, params, \"densityDpi\", 160);"
    "  SetIntField(env, params, \"screenWidth\", platform_display.width);
  SetIntField(env, params, \"screenHeight\", platform_display.height);
  SetIntField(env, params, \"densityDpi\", SnailXrUiDensityDpi());")
  snailxr_replace_once(legacy_source
    "  SetIntField(env, params, \"screenWidth\", start_display.width);
  SetIntField(env, params, \"screenHeight\", start_display.height);
  SetIntField(env, params, \"densityDpi\", 160);"
    "  SetIntField(env, params, \"screenWidth\", start_display.width);
  SetIntField(env, params, \"screenHeight\", start_display.height);
  SetIntField(env, params, \"densityDpi\", SnailXrUiDensityDpi());")
  snailxr_replace_once(legacy_source
    "      setenv(mocktail::runtime::kDisplaySizeEnvironment, display_size.c_str(),
             1);
      std::cout << \"  [window] host display \" << display_size << \" pixels\\n\""
    "      const char* virtual_ui = std::getenv(\"SNAILXR_ROBLOX_UI_SIZE\");
      const std::string effective_display =
          (virtual_ui != nullptr && virtual_ui[0] != '\\0') ? std::string(virtual_ui)
                                                            : display_size;
      setenv(mocktail::runtime::kDisplaySizeEnvironment,
             effective_display.c_str(), 1);
      std::cout << \"  [window] host display \" << effective_display << \" pixels\\n\"")
  snailxr_generated_source(mocktail_legacy_runtime src/legacy/legacy_runtime.cc
    "${legacy_source}")
  if(CMAKE_CXX_COMPILER_ID STREQUAL "GNU")
    set_source_files_properties("${CMAKE_BINARY_DIR}/snailxr-overlay/legacy_runtime.cc"
      PROPERTIES COMPILE_OPTIONS "-Wno-unused-result")
  endif()

  file(READ "${CMAKE_SOURCE_DIR}/src/jnivm/jnivm.cc" jnivm_source)
  snailxr_replace_once(jnivm_source
    "  SetIntFieldRaw(display_metrics, \"densityDpi\", 160);
  SetFloatFieldRaw(display_metrics, \"density\", 1.0f);
  SetFloatFieldRaw(display_metrics, \"scaledDensity\", 1.0f);
  SetFloatFieldRaw(display_metrics, \"xdpi\", 160.0f);
  SetFloatFieldRaw(display_metrics, \"ydpi\", 160.0f);
  const PlatformIdentity identity =
      CurrentVM() != nullptr ? CurrentVM()->GetPlatformIdentitySnapshot()
                             : PlatformIdentity{};
  SetIntFieldRaw(configuration, \"orientation\", 2);
  SetIntFieldRaw(configuration, \"densityDpi\", 160);
  SetIntFieldRaw(configuration, \"screenWidthDp\", host_window.width);
  SetIntFieldRaw(configuration, \"screenHeightDp\", host_window.height);
  SetIntFieldRaw(configuration, \"smallestScreenWidthDp\",
                 std::min(host_window.width, host_window.height));"
    "  const float ui_scale = []() {
    const char* raw = std::getenv(\"SNAILXR_ROBLOX_UI_SCALE\");
    if (raw == nullptr || raw[0] == '\\0') return 1.0f;
    char* end = nullptr;
    const float parsed = std::strtof(raw, &end);
    return (end != raw && *end == '\\0' && std::isfinite(parsed))
               ? std::clamp(parsed, 0.5f, 3.0f)
               : 1.0f;
  }();
  const int ui_dpi = static_cast<int>(std::lround(160.0f * ui_scale));
  const int width_dp = std::max(320, static_cast<int>(std::lround(host_window.width / ui_scale)));
  const int height_dp = std::max(240, static_cast<int>(std::lround(host_window.height / ui_scale)));
  SetIntFieldRaw(display_metrics, \"densityDpi\", ui_dpi);
  SetFloatFieldRaw(display_metrics, \"density\", ui_scale);
  SetFloatFieldRaw(display_metrics, \"scaledDensity\", ui_scale);
  SetFloatFieldRaw(display_metrics, \"xdpi\", 160.0f * ui_scale);
  SetFloatFieldRaw(display_metrics, \"ydpi\", 160.0f * ui_scale);
  const PlatformIdentity identity =
      CurrentVM() != nullptr ? CurrentVM()->GetPlatformIdentitySnapshot()
                             : PlatformIdentity{};
  SetIntFieldRaw(configuration, \"orientation\", 2);
  SetIntFieldRaw(configuration, \"densityDpi\", ui_dpi);
  SetIntFieldRaw(configuration, \"screenWidthDp\", width_dp);
  SetIntFieldRaw(configuration, \"screenHeightDp\", height_dp);
  SetIntFieldRaw(configuration, \"smallestScreenWidthDp\",
                 std::min(width_dp, height_dp));")
  snailxr_replace_once(jnivm_source
    "  SetIntFieldRaw(configuration, \"densityDpi\", 160);"
    "  const float cfg_ui_scale = []() {
    const char* raw = std::getenv(\"SNAILXR_ROBLOX_UI_SCALE\");
    if (raw == nullptr || raw[0] == '\\0') return 1.0f;
    char* end = nullptr;
    const float parsed = std::strtof(raw, &end);
    return (end != raw && *end == '\\0' && std::isfinite(parsed))
               ? std::clamp(parsed, 0.5f, 3.0f)
               : 1.0f;
  }();
  SetIntFieldRaw(configuration, \"densityDpi\",
                 static_cast<int>(std::lround(160.0f * cfg_ui_scale)));")
  snailxr_replace_once(jnivm_source
    "  SetIntFieldRaw(configuration, \"screenHeightDp\", config_window.height);
  SetIntFieldRaw(configuration, \"screenLayout\", 0);
  SetIntFieldRaw(configuration, \"screenWidthDp\", config_window.width);
  SetIntFieldRaw(configuration, \"smallestScreenWidthDp\",
                 std::min(config_window.width, config_window.height));"
    "  const int cfg_w_dp = std::max(320, static_cast<int>(std::lround(config_window.width / cfg_ui_scale)));
  const int cfg_h_dp = std::max(240, static_cast<int>(std::lround(config_window.height / cfg_ui_scale)));
  SetIntFieldRaw(configuration, \"screenHeightDp\", cfg_h_dp);
  SetIntFieldRaw(configuration, \"screenLayout\", 0);
  SetIntFieldRaw(configuration, \"screenWidthDp\", cfg_w_dp);
  SetIntFieldRaw(configuration, \"smallestScreenWidthDp\",
                 std::min(cfg_w_dp, cfg_h_dp));")
  snailxr_generated_source(mocktail_legacy_jnivm src/jnivm/jnivm.cc
    "#include <cmath>\n${jnivm_source}")
  target_include_directories(mocktail_legacy_jnivm PRIVATE "${CMAKE_SOURCE_DIR}/src/jnivm")

  # In-VR floating keyboard bridge: forward Roblox TextBox focus lifecycle to
  # SnailXR's `text_input.sock` and inject incoming UTF-8 / Backspace / Enter /
  # Escape edits straight into RobloxWindowInputRuntime without Wayland focus.
  file(READ "${CMAKE_SOURCE_DIR}/src/runtime/roblox_text_input_jni_bridge.cc" text_input_source)
  snailxr_replace_once(text_input_source
    "class ProductionTextInputBackend final
    : public RobloxTextInputJniBridgeBackend {
 public:
  explicit ProductionTextInputBackend(
      std::shared_ptr<RobloxWindowInputRuntime> runtime)
      : runtime_(std::move(runtime)) {}

  Status BeginTextFocusSession(RobloxTextFocusSession session) override {
    return runtime_->BeginTextFocusSession(std::move(session));
  }
  Status EndTextFocusSession(int64_t textbox_handle, uint64_t generation,
                             bool notify_native) override {
    return runtime_->EndTextFocusSession(textbox_handle, generation,
                                         notify_native);
  }
  bool IsTextFocusSessionActive(uint64_t generation) override {
    return runtime_->Snapshot().text_focus_generation == generation;
  }
  Status ReplaceFocusedTextFromEngine(uint64_t generation,
                                      std::string authoritative_utf8) override {
    return runtime_->ReplaceFocusedTextFromEngine(
        generation, std::move(authoritative_utf8));
  }"
    "class ProductionTextInputBackend final
    : public RobloxTextInputJniBridgeBackend {
 public:
  explicit ProductionTextInputBackend(
      std::shared_ptr<RobloxWindowInputRuntime> runtime)
      : runtime_(std::move(runtime)),
        snailxr_ipc_(snailxr::roblox::TextInputIpcClient::FromEnv()) {}

  Status BeginTextFocusSession(RobloxTextFocusSession session) override {
    const auto session_id = static_cast<std::uint32_t>(session.generation);
    const bool multiline = session.multiline;
    const bool password = session.text_input_type == 5 ||
                          session.text_input_type == 9 ||
                          session.text_input_type == 10;
    const std::string initial_copy = password ? std::string{} : session.initial_text;
    const Status status = runtime_->BeginTextFocusSession(std::move(session));
    if (status.ok() && snailxr_ipc_.enabled()) {
      snailxr_ipc_.SendOpen(session_id, multiline, password, initial_copy);
    }
    return status;
  }
  Status EndTextFocusSession(int64_t textbox_handle, uint64_t generation,
                             bool notify_native) override {
    const Status status = runtime_->EndTextFocusSession(
        textbox_handle, generation, notify_native);
    if (snailxr_ipc_.enabled()) {
      snailxr_ipc_.SendClose(static_cast<std::uint32_t>(generation));
    }
    return status;
  }
  bool IsTextFocusSessionActive(uint64_t generation) override {
    PollSnailXrTextInputLocked();
    return runtime_->Snapshot().text_focus_generation == generation;
  }
  Status ReplaceFocusedTextFromEngine(uint64_t generation,
                                      std::string authoritative_utf8) override {
    const std::string copy = authoritative_utf8;
    const Status status = runtime_->ReplaceFocusedTextFromEngine(
        generation, std::move(authoritative_utf8));
    if (status.ok() && snailxr_ipc_.enabled()) {
      snailxr_ipc_.SendSync(static_cast<std::uint32_t>(generation), copy);
    }
    return status;
  }")
  snailxr_replace_once(text_input_source
    "  bool RequestHideTextInput(uint64_t generation) override {
    return window::RequestHideTextInput(generation);
  }

 private:
  const std::shared_ptr<RobloxWindowInputRuntime> runtime_;
};"
    "  bool RequestHideTextInput(uint64_t generation) override {
    if (snailxr_ipc_.enabled()) {
      snailxr_ipc_.SendClose(static_cast<std::uint32_t>(generation));
    }
    return window::RequestHideTextInput(generation);
  }

 private:
  void InjectKeyTap(std::uint32_t scancode, std::uint32_t keycode,
                    std::uint32_t modifiers = 0) {
    platform::PlatformEvent down{};
    down.payload = platform::KeyEvent{true, false, scancode, keycode, modifiers};
    runtime_->InjectPlatformEvent(down);
    platform::PlatformEvent up{};
    up.payload = platform::KeyEvent{false, false, scancode, keycode, modifiers};
    runtime_->InjectPlatformEvent(up);
  }

  void PollSnailXrTextInputLocked() {
    if (!snailxr_ipc_.enabled()) {
      return;
    }
    snailxr_ipc_.Poll([this](const snailxr::roblox::TextInputIncoming& ev) {
      using Action = snailxr::roblox::TextInputAction;
      switch (ev.action) {
        case Action::kInsert: {
          platform::PlatformEvent event{};
          event.payload = platform::TextInputEvent{ev.text};
          runtime_->InjectPlatformEvent(event);
          break;
        }
        case Action::kBackspace:
          InjectKeyTap(SDL_SCANCODE_BACKSPACE, SDLK_BACKSPACE);
          break;
        case Action::kSubmit:
          InjectKeyTap(SDL_SCANCODE_RETURN, SDLK_RETURN);
          break;
        case Action::kDismiss:
          InjectKeyTap(SDL_SCANCODE_ESCAPE, SDLK_ESCAPE);
          break;
        case Action::kClear:
          InjectKeyTap(SDL_SCANCODE_A, SDLK_A,
                       static_cast<std::uint32_t>(SDL_KMOD_CTRL));
          InjectKeyTap(SDL_SCANCODE_BACKSPACE, SDLK_BACKSPACE);
          break;
      }
    });
  }

  const std::shared_ptr<RobloxWindowInputRuntime> runtime_;
  snailxr::roblox::TextInputIpcClient snailxr_ipc_;
};")
  snailxr_generated_source(mocktail_legacy_runtime
    src/runtime/roblox_text_input_jni_bridge.cc
    "#include <SDL3/SDL_keycode.h>\n#include <SDL3/SDL_scancode.h>\n#include \"text_input_ipc.h\"\n${text_input_source}")

  find_package(GTest REQUIRED)
  add_executable(snailxr-roblox-vr-tests "${SNAILXR_ROBLOX_OVERLAY_DIR}/tuning_test.cpp")
  target_link_libraries(snailxr-roblox-vr-tests PRIVATE snailxr_roblox_tuning GTest::gtest_main)
  add_test(NAME launcher-vr-tuning COMMAND snailxr-roblox-vr-tests)
endfunction()

function(snailxr_roblox_bridge_tuning source_variable)
  set(source "${${source_variable}}")
  # Live resolution: between two frames, on the render thread, rerun the guest
  # eye initializer at the new size. Its slots are shared_ptrs, so assigning
  # them again releases the previous framebuffers and textures.
  snailxr_replace_once(source
    "thread_local bool g_thread_presented = false;"
    "thread_local bool g_thread_presented = false;
thread_local bool g_frame_boundary = false;")
  snailxr_replace_once(source
    "  g_thread_presented = true;"
    "  g_thread_presented = true;
  g_frame_boundary = true;")
  snailxr_replace_once(source
    "  const auto original = original_state_getter();
  if (original != nullptr)"
    "  if (active_.load(std::memory_order_acquire) && g_frame_boundary &&
      ValidateObjectHeader(device_object) &&
      internal::InspectEyeResources(device_object) ==
          internal::EyeResourceState::kReady) {
    g_frame_boundary = false;
    auto* bytes = static_cast<std::uint8_t*>(device_object);
    auto* backend = ActiveVrBackend();
    std::uint32_t width = 0;
    std::uint32_t height = 0;
    std::uint32_t old_width = 0;
    std::uint32_t old_height = 0;
    std::memcpy(&old_width, bytes + kWidthOffset, sizeof(old_width));
    std::memcpy(&old_height, bytes + kHeightOffset, sizeof(old_height));
    if (backend && OpenXrBackendTestAccess::TargetEyeExtent(*backend, &width, &height) &&
        (width != old_width || height != old_height)) {
      void* device = ValidatedGraphicsDevice(device_object);
      Log(\"  [vr-resize] begin %ux%u -> %ux%u\\n\", old_width, old_height, width, height);
      if (device && OpenXrBackendTestAccess::ApplyEyeExtent(*backend, width, height)) {
        std::memcpy(bytes + kWidthOffset, &width, sizeof(width));
        std::memcpy(bytes + kHeightOffset, &height, sizeof(height));
        g_initializing_object = device_object;
        reinterpret_cast<EyeInitializerFn>(
            image_base_.load(std::memory_order_acquire) +
            profile_.eye_initializer_rva)(device_object, device);
        g_initializing_object = nullptr;
        Log(\"  [vr-resize] done %ux%u ready=%d\\n\", width, height,
            internal::InspectEyeResources(device_object) ==
                internal::EyeResourceState::kReady);
      }
    }
  }
  const auto original = original_state_getter();
  if (original != nullptr)")
  snailxr_replace_once(source
    "void RobloxVrDeviceBridge::OnPointerFrameCall(void* result, void* service) {"
    "void RobloxVrDeviceBridge::OnPointerFrameCall(void* result, void* service) {
  // The guest draws its visible ray from UserCFrame. Keep its hit-test on that
  // same ray instead of silently substituting a different OpenXR aim pose.
  const char* mode = std::getenv(\"SNAILXR_ROBLOX_POINTER\");
  if (mode && std::strcmp(mode, \"native\") == 0) return;")
  snailxr_replace_once(source
    "      const auto pose = backend->PublishedHeadPose();"
    "      static snailxr::roblox::HomeView home_view;
      static const bool auto_center = [] {
        const char* value = std::getenv(\"SNAILXR_ROBLOX_HOME_AUTO_CENTER\");
        return value && std::strcmp(value, \"1\") == 0;
      }();
      static const auto home_offset = snailxr::roblox::ParseHomeOffset(
          std::getenv(\"SNAILXR_ROBLOX_HOME_OFFSET\"));
      const auto before = home_view.recenter_count();
      const auto raw = backend->PublishedHeadPose();
      auto pose = home_view.Update(raw, snailxr::roblox::HomeActive(),
          snailxr::roblox::HomeGeneration(), mocktail::vr::perf::NowNs(),
          auto_center, home_offset, snailxr::roblox::HomeResetSeq());
      static const bool grip_hands = [] {
        const char* value = std::getenv(\"SNAILXR_ROBLOX_HAND\");
        return value && std::strcmp(value, \"grip\") == 0;
      }();
      if (!grip_hands && contract_ != nullptr) {
        int hand_pitch = 0;
        std::memcpy(&hand_pitch, reinterpret_cast<void*>(
            image_base() + contract_->hand_pitch_storage_rva), sizeof(hand_pitch));
        snailxr::roblox::AlignHandsToAim(pose, static_cast<float>(hand_pitch));
      }
      if (home_view.recenter_count() != before)
        Log(\"  [vr-home] recentered hold_ms=1500 frame=%llu\\n\",
            static_cast<unsigned long long>(pose.frame));")
  set(${source_variable} "#include \"eye_resize.h\"\n#include \"home_view.h\"\n#include \"mocktail/vr/vr_perf.h\"\n${source}" PARENT_SCOPE)
endfunction()
