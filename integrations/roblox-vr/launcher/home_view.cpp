#include "home_view.h"

#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <mutex>

namespace snailxr::roblox
{
namespace
{
std::atomic<bool> home_active{false};
std::atomic<std::uint64_t> home_generation{0};
std::atomic<std::uint64_t> home_reset_seq{0};

using namespace mocktail::vr::pose;

bool ValidHead(const mocktail::vr::ScriptedPoseSample & sample)
{
	Quat normalized;
	return sample.valid && std::isfinite(sample.position[0]) &&
	       std::isfinite(sample.position[1]) && std::isfinite(sample.position[2]) &&
	       QuatNormalize({sample.orientation[0], sample.orientation[1], sample.orientation[2], sample.orientation[3]}, &normalized);
}

void Transform(const Pose & inverse, float * position, float * orientation)
{
	const Pose result = PoseMultiply(
	        inverse, {{position[0], position[1], position[2]}, {orientation[0], orientation[1], orientation[2], orientation[3]}});
	position[0] = result.position.x;
	position[1] = result.position.y;
	position[2] = result.position.z;
	orientation[0] = result.orientation.x;
	orientation[1] = result.orientation.y;
	orientation[2] = result.orientation.z;
	orientation[3] = result.orientation.w;
}

Pose BuildOrigin(const mocktail::vr::ScriptedPoseSample & raw, HomeOffset offset)
{
	Quat orientation;
	(void)QuatNormalize({raw.orientation[0], raw.orientation[1], raw.orientation[2], raw.orientation[3]}, &orientation);
	const auto forward = QuatRotate(orientation, {0, 0, -1});
	// Keep gravity upright: only recenter yaw, never bake head tilt into the world.
	const float yaw = std::atan2(-forward.x, -forward.z);
	const Quat yaw_q{0, std::sin(yaw / 2), 0, std::cos(yaw / 2)};
	const Vec3 local_offset{
	        std::isfinite(offset.x) ? std::clamp(offset.x, -3.f, 3.f) : 0.f,
	        std::isfinite(offset.y) ? std::clamp(offset.y, -3.f, 3.f) : 0.f,
	        std::isfinite(offset.z) ? std::clamp(offset.z, -3.f, 3.f) : 0.f};
	const auto world_offset = QuatRotate(yaw_q, local_offset);
	return {{raw.position[0] - world_offset.x,
	         raw.position[1] - world_offset.y,
	         raw.position[2] - world_offset.z},
	        yaw_q};
}
} // namespace

HomeOffset ParseHomeOffset(const char * spec, HomeOffset fallback)
{
	if (spec == nullptr || spec[0] == '\0')
		return fallback;
	float x = 0.f, y = 0.f, z = 0.f;
	if (std::sscanf(spec, "%f,%f,%f", &x, &y, &z) != 3 ||
	    !std::isfinite(x) || !std::isfinite(y) || !std::isfinite(z))
		return fallback;
	return {std::clamp(x, -3.f, 3.f), std::clamp(y, -3.f, 3.f), std::clamp(z, -3.f, 3.f)};
}

void SetHomeActive(bool active)
{
	const char * vr = std::getenv("MOCKTAIL_VR_ENABLED");
	active = active && vr && std::strcmp(vr, "1") == 0;
	if (home_active.exchange(active, std::memory_order_acq_rel) != active)
	{
		home_generation.fetch_add(1, std::memory_order_acq_rel);
		std::fprintf(stderr, "  [vr-home] phase=%s recenter=%s\n", active ? "home" : "experience", active ? "enabled" : "blocked");
	}
}

bool HomeActive()
{
	return home_active.load(std::memory_order_acquire);
}
std::uint64_t HomeGeneration()
{
	return home_generation.load(std::memory_order_acquire);
}
void NotifyHomeResetRequested()
{
	home_reset_seq.fetch_add(1, std::memory_order_acq_rel);
}
std::uint64_t HomeResetSeq()
{
	return home_reset_seq.load(std::memory_order_acquire);
}

mocktail::vr::ScriptedPoseSample HomeView::Update(
        const mocktail::vr::ScriptedPoseSample & raw,
        bool home,
        std::uint64_t generation,
        std::uint64_t now_ns,
        bool auto_center,
        HomeOffset home_offset,
        std::uint64_t reset_seq)
{
	if (!home || generation != generation_)
	{
		generation_ = generation;
		recentered_ = false;
		latched_ = false;
		auto_centered_without_hands_ = false;
		manual_recentered_ = false;
		held_since_ = 0;
		last_reset_seq_ = reset_seq;
	}
	if (!home)
		return raw;
	// OpenXR reference-space / Space Drag double-tap reset: recenter Roblox Home
	// immediately so both Space Drag and Home return to center together.
	if (reset_seq != last_reset_seq_)
	{
		last_reset_seq_ = reset_seq;
		if (ValidHead(raw))
		{
			origin_ = BuildOrigin(raw, home_offset);
			recentered_ = true;
			auto_centered_without_hands_ = false;
			manual_recentered_ = true;
			++recenter_count_;
		}
	}
	const bool hands_tracked =
	        raw.controllers_connected && (raw.hands[0].grip_valid || raw.hands[1].grip_valid);
	if (auto_center && ValidHead(raw) &&
	    (!recentered_ || (auto_centered_without_hands_ && hands_tracked && !manual_recentered_)))
	{
		origin_ = BuildOrigin(raw, home_offset);
		recentered_ = true;
		auto_centered_without_hands_ = !hands_tracked;
		++recenter_count_;
	}
	// Left Menu (channel 27) is owned by SnailXR's overlay/space-drag gate,
	// so also allow holding Left X + Left Y (channels 24 + 25) for 1.5 s in
	// Roblox Home while keeping Left Menu working for other OpenXR runtimes.
	const bool left_menu_held = raw.controller_channels[27] > .5f;
	const bool left_xy_held = raw.controller_channels[24] > .5f &&
	                          raw.controller_channels[25] > .5f;
	const bool held = ValidHead(raw) && raw.controllers_connected &&
	                  raw.hands[0].grip_valid && (left_menu_held || left_xy_held);
	if (!held)
	{
		held_since_ = 0;
		latched_ = false;
	}
	else if (!latched_)
	{
		if (held_since_ == 0 || now_ns < held_since_)
			held_since_ = now_ns;
		if (now_ns - held_since_ >= kHoldNs)
		{
			origin_ = BuildOrigin(raw, home_offset);
			latched_ = true;
			recentered_ = true;
			auto_centered_without_hands_ = false;
			manual_recentered_ = true;
			++recenter_count_;
		}
	}
	if (!recentered_ || !raw.valid)
		return raw;
	auto result = raw;
	const auto inverse = PoseInverse(origin_);
	Transform(inverse, result.position, result.orientation);
	if (result.floor_valid)
		Transform(inverse, result.floor_position, result.floor_orientation);
	for (auto & hand: result.hands)
	{
		if (hand.grip_valid)
			Transform(inverse, hand.grip_position, hand.grip_orientation);
		if (hand.aim_valid)
			Transform(inverse, hand.aim_position, hand.aim_orientation);
	}
	return result;
}

void AlignHandsToAim(mocktail::vr::ScriptedPoseSample & sample, float guest_hand_pitch_degrees)
{
	using namespace mocktail::vr::pose;
	if (!std::isfinite(guest_hand_pitch_degrees) || std::abs(guest_hand_pitch_degrees) > 180)
		return;
	// The guest applies Rx(-pitch) to what we hand over.
	const float half = guest_hand_pitch_degrees * kPi / 360.f;
	const Quat undo{std::sin(half), 0, 0, std::cos(half)};
	for (auto & hand: sample.hands)
	{
		if (!hand.grip_valid || !hand.aim_valid)
			continue;
		Quat aligned;
		if (!QuatNormalize(QuatMultiply({hand.aim_orientation[0], hand.aim_orientation[1],
		                                 hand.aim_orientation[2], hand.aim_orientation[3]},
		                                undo),
		                   &aligned))
			continue;
		hand.grip_orientation[0] = aligned.x;
		hand.grip_orientation[1] = aligned.y;
		hand.grip_orientation[2] = aligned.z;
		hand.grip_orientation[3] = aligned.w;
	}
}
} // namespace snailxr::roblox
