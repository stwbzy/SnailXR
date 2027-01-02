#include "render_tuning.h"

#include <algorithm>
#include <cmath>

namespace snailxr::roblox
{
std::uint32_t ScaledExtent(std::uint32_t recommended, std::uint32_t maximum, double scale)
{
	if (!recommended || !maximum || !std::isfinite(scale) || scale < .75 || scale > 1.75)
		return 0;
	const double pixels = std::ceil(recommended * scale / 4.0) * 4.0;
	return static_cast<std::uint32_t>(std::min(pixels, static_cast<double>(maximum)));
}

EyeExtent TunedEyeExtent(const RenderTuning & tuning, std::uint32_t recommended_width,
                         std::uint32_t recommended_height, std::uint32_t max_width,
                         std::uint32_t max_height)
{
	std::uint32_t width = recommended_width;
	std::uint32_t height = recommended_height;
	if (!width || !height || !max_width || !max_height)
		return {};
	if (tuning.legacy)
		return {width, height, 1.0};
	if (width == kDesktopEyeWidth && height == kDesktopEyeHeight)
	{
		width = std::min(kMinVrEyeWidth, max_width);
		height = std::min(kMinVrEyeHeight, max_height);
	}
	const double scale = std::min({tuning.scale,
	                               static_cast<double>(max_width) / width,
	                               static_cast<double>(max_height) / height});
	// A recommendation above the maximum yields a scale ScaledExtent rejects.
	return {ScaledExtent(width, max_width, scale), ScaledExtent(height, max_height, scale), scale};
}
} // namespace snailxr::roblox
