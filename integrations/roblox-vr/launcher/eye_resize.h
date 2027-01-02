#pragma once

// Live eye resolution. Mocktail's header already befriends this struct, which
// lets the overlay reach the backend without patching the pinned checkout.
#include "mocktail/vr/openxr_backend.h"

#include <cstdint>

namespace mocktail::vr
{
struct OpenXrBackendTestAccess
{
	// Called from the frame cycle with the backend mutex held.
	static void PollEyeExtent(OpenXrBackend & backend);
	// Extent the runtime currently asks for, once stable.
	static bool TargetEyeExtent(OpenXrBackend & backend, std::uint32_t * width, std::uint32_t * height);
	// Recreates the XR swapchains at the new size and drops the eye bindings.
	// The guest eye resources must be recreated right after a true return.
	static bool ApplyEyeExtent(OpenXrBackend & backend, std::uint32_t width, std::uint32_t height);
};
} // namespace mocktail::vr
