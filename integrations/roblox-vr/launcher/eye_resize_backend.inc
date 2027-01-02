// Appended to the generated openxr_backend.cc (same translation unit).
namespace mocktail::vr
{
namespace
{
struct LiveExtentState
{
	snailxr::roblox::ExtentDebouncer debouncer;
	snailxr::roblox::EyeExtent target;
	void * session = nullptr;
	std::uint64_t next_poll_ns = 0;
};
LiveExtentState g_live_extent; // guarded by OpenXrBackend::mutex_
} // namespace

void OpenXrBackendTestAccess::PollEyeExtent(OpenXrBackend & backend)
{
	static const bool enabled = EnvString("SNAILXR_ROBLOX_LIVE_RESOLUTION", "1") != "0";
	const std::uint64_t now = perf::NowNs();
	if (!enabled || backend.graphics_api_ != VrGraphicsApi::kVulkan ||
	    now < g_live_extent.next_poll_ns)
		return;
	// Poll at ~8 Hz (120 ms) with 2-sample debounce so manual render-scale slider
	// changes apply in ~150-240 ms without thrashing while actively dragging.
	g_live_extent.next_poll_ns = now + 120'000'000ULL;
	if (g_live_extent.session != backend.xr_session_)
	{
		g_live_extent.debouncer = {};
		g_live_extent.target = {};
		g_live_extent.session = backend.xr_session_;
	}
	std::array<XrViewConfigurationView, 2> views{};
	for (auto & view: views)
		view = XrInfo<XrViewConfigurationView>(XR_TYPE_VIEW_CONFIGURATION_VIEW);
	std::uint32_t count = 0;
	// Not fatal: a failed poll just keeps the current size.
	if (XR_FAILED(xrEnumerateViewConfigurationViews(
	            static_cast<XrInstance>(backend.xr_instance_),
	            static_cast<XrSystemId>(backend.xr_system_),
	            XR_VIEW_CONFIGURATION_TYPE_PRIMARY_STEREO, 2, &count, views.data())) ||
	    count != 2)
		return;
	const char * preset = std::getenv("SNAILXR_ROBLOX_VR_QUALITY");
	const auto extent = snailxr::roblox::TunedEyeExtent(
	        snailxr::roblox::Tuning(preset ? preset : "legacy"),
	        std::max(views[0].recommendedImageRectWidth, views[1].recommendedImageRectWidth),
	        std::max(views[0].recommendedImageRectHeight, views[1].recommendedImageRectHeight),
	        std::min(views[0].maxImageRectWidth, views[1].maxImageRectWidth),
	        std::min(views[0].maxImageRectHeight, views[1].maxImageRectHeight));
	if (g_live_extent.debouncer.Sample(extent))
		g_live_extent.target = extent;
}

bool OpenXrBackendTestAccess::TargetEyeExtent(OpenXrBackend & backend, std::uint32_t * width,
                                              std::uint32_t * height)
{
	std::lock_guard<std::mutex> lock(backend.mutex_);
	if (!backend.xr_session_ || g_live_extent.session != backend.xr_session_ ||
	    !g_live_extent.target.width)
		return false;
	*width = g_live_extent.target.width;
	*height = g_live_extent.target.height;
	return true;
}

bool OpenXrBackendTestAccess::ApplyEyeExtent(OpenXrBackend & backend, std::uint32_t width,
                                             std::uint32_t height)
{
	std::lock_guard<std::mutex> lock(backend.mutex_);
	if (!backend.xr_session_ || !backend.vk_ || !backend.vk_device_)
		return false;
	if (IdleHostDevice(backend.vk_->DeviceWaitIdle, backend.vk_device_) != VK_SUCCESS)
		return false;
	const std::uint32_t old_width = backend.xr_eye_width_[0];
	const std::uint32_t old_height = backend.xr_eye_height_[0];
	const auto recreate = [&](std::uint32_t w, std::uint32_t h, std::string * error) {
		backend.DestroySwapchains();
		for (int eye = 0; eye < 2; ++eye)
		{
			backend.xr_eye_width_[eye] = w;
			backend.xr_eye_height_[eye] = h;
		}
		return backend.CreateSwapchains(error);
	};
	std::string error;
	if (!recreate(width, height, &error))
	{
		Log("  [vr-resize] swapchains %ux%u failed: %s; restoring %ux%u\n",
		    width, height, error.c_str(), old_width, old_height);
		if (!recreate(old_width, old_height, &error))
			Log("  [vr-resize] restore failed: %s\n", error.c_str());
		return false;
	}
	backend.eyes_[0] = {};
	backend.eyes_[1] = {};
	backend.eyes_bound_.store(false, std::memory_order_release);
	return true;
}
} // namespace mocktail::vr
