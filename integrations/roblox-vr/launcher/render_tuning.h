#pragma once

#include <cstdint>
#include <string_view>

namespace snailxr::roblox
{

struct RenderTuning
{
	double scale;
	int msaa;
	int texture_budget_mb;
	bool low_lod;
	bool legacy;
	bool valid = true;
};

inline RenderTuning Tuning(std::string_view profile)
{
	if (profile == "balanced")
		return {1.25, 2, 512, false, false};
	if (profile == "quality")
		return {1.5, 4, 1024, false, false};
	if (profile == "performance")
		return {1.0, 1, 512, true, false};
	if (profile == "legacy")
		return {1.0, 1, 128, true, true};
	return {1.0, 1, 128, true, true, false};
}

inline constexpr std::uint32_t kMinVrEyeWidth = 1440;
inline constexpr std::uint32_t kMinVrEyeHeight = 1584;

std::uint32_t ScaledExtent(std::uint32_t recommended, std::uint32_t maximum, double scale);

// What SnailXR reports while it still streams the desktop, before the first
// immersive frame. Only this exact size is replaced; any other one is the
// user's choice and is honoured.
inline constexpr std::uint32_t kDesktopEyeWidth = 960;
inline constexpr std::uint32_t kDesktopEyeHeight = 1080;

struct EyeExtent
{
	std::uint32_t width = 0;
	std::uint32_t height = 0;
	double scale = 1.0;
	bool operator==(const EyeExtent & other) const
	{
		return width == other.width && height == other.height;
	}
};

// Eye size to render for a runtime recommendation. {0, 0} if unusable.
EyeExtent TunedEyeExtent(const RenderTuning & tuning, std::uint32_t recommended_width,
                         std::uint32_t recommended_height, std::uint32_t max_width,
                         std::uint32_t max_height);

// Reports an extent once it was seen in two consecutive samples.
class ExtentDebouncer
{
	EyeExtent last_{};

public:
	bool Sample(const EyeExtent & extent)
	{
		const bool stable = extent.width && extent.height && extent == last_;
		last_ = extent;
		return stable;
	}
};
} // namespace snailxr::roblox
