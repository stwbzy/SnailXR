#pragma once

#include <cstdint>

#include "mocktail/vr/openxr_backend.h"
#include "mocktail/vr/vr_pose_math.h"

namespace snailxr::roblox
{

// Only the authoritative host lifecycle can grant access to home controls.
void SetHomeActive(bool active);
bool HomeActive();
std::uint64_t HomeGeneration();
void NotifyHomeResetRequested();
std::uint64_t HomeResetSeq();

// Roblox draws the hand's laser from its UserCFrame, which it derives from the
// grip pose: the ray leaves the top of the controller. Point the hand along the
// OpenXR aim pose instead, undoing the pitch the guest applies afterwards.
void AlignHandsToAim(mocktail::vr::ScriptedPoseSample & sample, float guest_hand_pitch_degrees);

struct HomeOffset
{
	float x = 0.f;
	float y = 0.f;
	float z = 0.f;
};

// Parse "x,y,z" metres offset for Roblox Home (clamped to [-3, 3] m per axis).
HomeOffset ParseHomeOffset(const char * spec, HomeOffset fallback = {});

class HomeView
{
public:
	static constexpr std::uint64_t kHoldNs = 1500000000ULL;
	mocktail::vr::ScriptedPoseSample Update(
	        const mocktail::vr::ScriptedPoseSample & raw,
	        bool home,
	        std::uint64_t generation,
	        std::uint64_t now_ns,
	        bool auto_center = false,
	        HomeOffset home_offset = {},
	        std::uint64_t reset_seq = 0);
	bool recentered() const
	{
		return recentered_;
	}
	std::uint64_t recenter_count() const
	{
		return recenter_count_;
	}

private:
	mocktail::vr::pose::Pose origin_{};
	std::uint64_t generation_ = 0;
	std::uint64_t held_since_ = 0;
	std::uint64_t recenter_count_ = 0;
	std::uint64_t last_reset_seq_ = 0;
	bool latched_ = false;
	bool recentered_ = false;
	bool auto_centered_without_hands_ = false;
	bool manual_recentered_ = false;
};

} // namespace snailxr::roblox
