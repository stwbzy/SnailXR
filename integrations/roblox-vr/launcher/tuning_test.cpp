#include "home_view.h"
#include "render_tuning.h"
#include "text_input_ipc.h"

#include <gtest/gtest.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#include <cmath>
#include <cstdio>
#include <cstring>
#include <limits>
#include <string>
#include <vector>

using namespace snailxr::roblox;
using mocktail::vr::ScriptedPoseSample;

namespace
{
ScriptedPoseSample Head(bool held = true)
{
	ScriptedPoseSample sample;
	sample.valid = true;
	sample.frame = 1;
	sample.controllers_connected = true;
	sample.hands[0].grip_valid = true;
	sample.hands[0].aim_valid = true;
	sample.position[0] = .7f;
	sample.position[1] = -.95f;
	sample.position[2] = -.2f;
	sample.controller_channels[27] = held ? 1.f : 0.f;
	return sample;
}

TEST(HomeView, ShortPressNeverRecenters)
{
	HomeView view;
	view.Update(Head(), true, 1, 1);
	view.Update(Head(), true, 1, HomeView::kHoldNs);
	EXPECT_FALSE(view.recentered());
	view.Update(Head(false), true, 1, HomeView::kHoldNs + 1);
	EXPECT_EQ(view.recenter_count(), 0u);
}

TEST(HomeView, LongPressCentersHeadAndRequiresReleaseToRepeat)
{
	HomeView view;
	view.Update(Head(), true, 1, 1);
	const auto result = view.Update(Head(), true, 1, HomeView::kHoldNs + 1);
	for (float value: result.position)
		EXPECT_NEAR(value, 0, .00001);
	EXPECT_EQ(view.recenter_count(), 1u);
	view.Update(Head(), true, 1, HomeView::kHoldNs * 10);
	EXPECT_EQ(view.recenter_count(), 1u);
	view.Update(Head(false), true, 1, HomeView::kHoldNs * 10 + 1);
	view.Update(Head(), true, 1, HomeView::kHoldNs * 10 + 2);
	view.Update(Head(), true, 1, HomeView::kHoldNs * 11 + 2);
	EXPECT_EQ(view.recenter_count(), 2u);
}

TEST(HomeView, NeverTransformsAnExperienceOrJoiningFrame)
{
	HomeView view;
	view.Update(Head(), true, 1, 1);
	view.Update(Head(), true, 1, HomeView::kHoldNs + 1);
	const auto result = view.Update(Head(), false, 2, HomeView::kHoldNs * 3);
	EXPECT_FLOAT_EQ(result.position[1], Head().position[1]);
	EXPECT_FALSE(view.recentered());
	EXPECT_EQ(view.recenter_count(), 1u);
}

TEST(HomeView, HomeReturnRequiresNewDeliberatePress)
{
	HomeView view;
	view.Update(Head(), true, 1, 1);
	view.Update(Head(), true, 1, HomeView::kHoldNs + 1);
	const auto result = view.Update(Head(), true, 3, HomeView::kHoldNs * 3);
	EXPECT_FLOAT_EQ(result.position[1], Head().position[1]);
	EXPECT_EQ(view.recenter_count(), 1u);
}

TEST(HomeView, TrackingLossCancelsHold)
{
	HomeView view;
	view.Update(Head(), true, 1, 1);
	auto invalid = Head();
	invalid.valid = false;
	view.Update(invalid, true, 1, HomeView::kHoldNs);
	view.Update(Head(), true, 1, HomeView::kHoldNs + 1);
	EXPECT_FALSE(view.recentered());
}

TEST(HomeView, SleepingControllersCannotRecenter)
{
	HomeView view;
	auto invalid = Head();
	invalid.controllers_connected = false;
	view.Update(invalid, true, 1, 1);
	view.Update(invalid, true, 1, HomeView::kHoldNs * 2);
	EXPECT_FALSE(view.recentered());
}

TEST(HomeView, InvalidCoordinatesCannotBecomeAnOrigin)
{
	HomeView view;
	auto invalid = Head();
	invalid.position[1] = std::numeric_limits<float>::quiet_NaN();
	view.Update(invalid, true, 1, 1);
	view.Update(invalid, true, 1, HomeView::kHoldNs * 2);
	EXPECT_FALSE(view.recentered());
}

TEST(HomeView, RigidTransformPreservesHandAndFloorRelativeDistances)
{
	HomeView view;
	auto sample = Head();
	sample.floor_valid = true;
	sample.floor_position[1] = -1.5f;
	sample.hands[0].grip_position[1] = -1.1f;
	sample.hands[0].aim_position[1] = -.8f;
	view.Update(sample, true, 1, 1);
	const auto result = view.Update(sample, true, 1, HomeView::kHoldNs + 1);
	EXPECT_NEAR(result.floor_position[1] - result.position[1], -.55f, .00001);
	EXPECT_NEAR(result.hands[0].grip_position[1] - result.position[1], -.15f, .00001);
	EXPECT_NEAR(result.hands[0].aim_position[1] - result.position[1], .15f, .00001);
	EXPECT_FLOAT_EQ(result.eye_offset[0][0], sample.eye_offset[0][0]);
	EXPECT_EQ(result.frame, sample.frame);
}

TEST(HomeView, RecentersYawButNotHeadPitch)
{
	HomeView view;
	auto sample = Head();
	using namespace mocktail::vr::pose;
	const auto q = QuatMultiply({0, std::sin(.6f), 0, std::cos(.6f)},
	                            {std::sin(.1f), 0, 0, std::cos(.1f)});
	sample.orientation[0] = q.x;
	sample.orientation[1] = q.y;
	sample.orientation[2] = q.z;
	sample.orientation[3] = q.w;
	view.Update(sample, true, 1, 1);
	const auto result = view.Update(sample, true, 1, HomeView::kHoldNs + 1);
	EXPECT_NEAR(result.orientation[0], std::sin(.1f), .00001);
	EXPECT_NEAR(result.orientation[1], 0, .00001);
	EXPECT_NEAR(result.orientation[3], std::cos(.1f), .00001);
}

TEST(HomeView, AutoCenterCentersFirstHomeFrameOnly)
{
	HomeView view;
	auto sample = Head(false);
	const auto first = view.Update(sample, true, 1, 1, true);
	for (float value: first.position)
		EXPECT_NEAR(value, 0, .00001);
	EXPECT_TRUE(view.recentered());
	EXPECT_EQ(view.recenter_count(), 1u);
	// Experiences are never transformed even with auto_center enabled.
	const auto exp = view.Update(sample, false, 2, 2, true);
	EXPECT_FLOAT_EQ(exp.position[1], sample.position[1]);
	EXPECT_FALSE(view.recentered());
}

TEST(HomeView, LeftXYChordRecentersWithoutLeftMenu)
{
	HomeView view;
	auto only_x = Head(false);
	only_x.controller_channels[24] = 1.f;
	view.Update(only_x, true, 1, 1);
	view.Update(only_x, true, 1, HomeView::kHoldNs + 10);
	EXPECT_FALSE(view.recentered());

	auto only_y = Head(false);
	only_y.controller_channels[25] = 1.f;
	view.Update(only_y, true, 1, HomeView::kHoldNs + 20);
	view.Update(only_y, true, 1, HomeView::kHoldNs * 3);
	EXPECT_FALSE(view.recentered());

	auto xy = Head(false);
	xy.controller_channels[24] = 1.f;
	xy.controller_channels[25] = 1.f;
	view.Update(xy, true, 1, HomeView::kHoldNs * 4);
	const auto centered = view.Update(xy, true, 1, HomeView::kHoldNs * 5 + 1);
	EXPECT_TRUE(view.recentered());
	EXPECT_EQ(view.recenter_count(), 1u);
	for (float value: centered.position)
		EXPECT_NEAR(value, 0, .00001);

	// Never transforms an experience frame even when X+Y are held.
	const auto in_exp = view.Update(xy, false, 2, HomeView::kHoldNs * 7);
	EXPECT_FLOAT_EQ(in_exp.position[1], xy.position[1]);
	EXPECT_FALSE(view.recentered());
}

TEST(HomeView, HomeOffsetStepsClearOfAvatarPreservingHandDistances)
{
	const auto parsed = ParseHomeOffset("0,0.05,-0.75");
	EXPECT_NEAR(parsed.x, 0.f, .0001f);
	EXPECT_NEAR(parsed.y, 0.05f, .0001f);
	EXPECT_NEAR(parsed.z, -0.75f, .0001f);
	EXPECT_NEAR(ParseHomeOffset("invalid", {0.f, 0.f, -0.5f}).z, -0.5f, .0001f);

	HomeView view;
	auto sample = Head(false);
	sample.hands[0].grip_position[0] = sample.position[0] - 0.2f;
	sample.hands[0].grip_position[1] = sample.position[1] - 0.3f;
	sample.hands[0].grip_position[2] = sample.position[2] - 0.4f;
	const auto centered = view.Update(sample, true, 1, 1, true, parsed);
	EXPECT_NEAR(centered.position[0], 0.f, .0001f);
	EXPECT_NEAR(centered.position[1], 0.05f, .0001f);
	EXPECT_NEAR(centered.position[2], -0.75f, .0001f);
	// Relative hand vector stays rigidly preserved.
	EXPECT_NEAR(centered.hands[0].grip_position[0] - centered.position[0], -0.2f, .0001f);
	EXPECT_NEAR(centered.hands[0].grip_position[1] - centered.position[1], -0.3f, .0001f);
	EXPECT_NEAR(centered.hands[0].grip_position[2] - centered.position[2], -0.4f, .0001f);
}

TEST(HomeView, AutoCenterReanchorsOnceWhenControllersWakeUp)
{
	HomeView view;
	// Headset starts resting on the desk before controllers wake up.
	auto desk = Head(false);
	desk.position[1] = -1.1f;
	desk.controllers_connected = false;
	desk.hands[0].grip_valid = false;
	desk.hands[1].grip_valid = false;
	const auto initial = view.Update(desk, true, 1, 1, true);
	EXPECT_NEAR(initial.position[1], 0.f, .0001f);
	EXPECT_EQ(view.recenter_count(), 1u);

	// User puts on the headset and wakes a controller: re-anchors ONCE cleanly.
	auto worn = Head(false);
	worn.position[0] = -0.8f;
	worn.position[1] = 0.0f;
	worn.position[2] = -0.4f;
	worn.controllers_connected = true;
	worn.hands[0].grip_valid = true;
	const auto anchored = view.Update(worn, true, 1, 2, true);
	EXPECT_NEAR(anchored.position[0], 0.f, .0001f);
	EXPECT_NEAR(anchored.position[1], 0.f, .0001f);
	EXPECT_NEAR(anchored.position[2], 0.f, .0001f);
	EXPECT_EQ(view.recenter_count(), 2u);

	// Subsequent head movement is tracked normally without re-anchoring again.
	worn.position[0] = -0.6f;
	const auto moved = view.Update(worn, true, 1, 3, true);
	EXPECT_NEAR(moved.position[0], 0.2f, .0001f);
	EXPECT_EQ(view.recenter_count(), 2u);
}

TEST(HomeView, SpaceDragDoubleTapResetRecentersHomeOnlyAndNeverAffectsExperience)
{
	HomeView view;
	auto sample = Head(false);
	const auto initial = view.Update(sample, true, 1, 1, true, {}, 0);
	EXPECT_NEAR(initial.position[0], 0.f, .0001f);
	EXPECT_EQ(view.recenter_count(), 1u);

	// User walks/shifts after initial anchor, then double-taps Space Drag in Home.
	sample.position[0] += 0.65f;
	sample.position[2] -= 0.40f;
	const auto shifted = view.Update(sample, true, 1, 2, true, {}, 0);
	EXPECT_NEAR(shifted.position[0], 0.65f, .0001f);
	const auto reset = view.Update(sample, true, 1, 3, true, {}, 1);
	EXPECT_NEAR(reset.position[0], 0.f, .0001f);
	EXPECT_NEAR(reset.position[1], 0.f, .0001f);
	EXPECT_NEAR(reset.position[2], 0.f, .0001f);
	EXPECT_EQ(view.recenter_count(), 2u);

	// Inside a Roblox experience: double-tap reset must leave the raw pose untouched
	// and never replay as a stale Home recenter.
	auto in_game = Head(false);
	in_game.position[0] = 0.8f;
	const auto exp = view.Update(in_game, false, 2, 4, true, {}, 2);
	EXPECT_FLOAT_EQ(exp.position[0], 0.8f);
	EXPECT_FALSE(view.recentered());
	EXPECT_EQ(view.recenter_count(), 2u);

	// Returning to Home with auto_center=false does not replay the in-game reset.
	const auto back_home = view.Update(in_game, true, 3, 5, false, {}, 2);
	EXPECT_FLOAT_EQ(back_home.position[0], 0.8f);
	EXPECT_FALSE(view.recentered());
}

TEST(RenderTuning, BalancedAllocatesRealQuestSizedEyes)
{
	const auto tuning = Tuning("balanced");
	EXPECT_EQ(ScaledExtent(1465, 16384, tuning.scale), 1832u);
	EXPECT_EQ(ScaledExtent(1535, 16384, tuning.scale), 1920u);
	EXPECT_EQ(tuning.msaa, 2);
}

TEST(RenderTuning, QualityAndPerformanceAreExplicitChoices)
{
	EXPECT_EQ(Tuning("quality").msaa, 4);
	EXPECT_GT(Tuning("quality").scale, Tuning("balanced").scale);
	EXPECT_EQ(Tuning("performance").scale, 1);
	EXPECT_TRUE(Tuning("legacy").legacy);
	EXPECT_FALSE(Tuning("unknown").valid);
}

TEST(RenderTuning, CannotExceedRuntimeLimits)
{
	EXPECT_EQ(ScaledExtent(1465, 1600, 1.25), 1600u);
}

TEST(RenderTuning, InvalidExtentAndScaleFailClosed)
{
	EXPECT_EQ(ScaledExtent(0, 16384, 1), 0u);
	EXPECT_EQ(ScaledExtent(1000, 0, 1), 0u);
	EXPECT_EQ(ScaledExtent(1000, 16384, 100), 0u);
	EXPECT_EQ(ScaledExtent(1000, 16384, std::numeric_limits<double>::quiet_NaN()), 0u);
}
TEST(EyeExtent, HonoursAUserSizeBelowTheDesktopReplacement)
{
	const auto extent = TunedEyeExtent(Tuning("balanced"), 1008, 1108, 4096, 4096);
	EXPECT_EQ(extent.width, 1260u);
	EXPECT_EQ(extent.height, 1388u);
}

TEST(EyeExtent, ReplacesOnlyTheDesktopPlaceholder)
{
	const auto extent = TunedEyeExtent(Tuning("balanced"), 960, 1080, 4096, 4096);
	EXPECT_EQ(extent.width, 1800u);
	EXPECT_EQ(extent.height, 1980u);
}

TEST(EyeExtent, LegacyIsUntouchedAndLimitsApply)
{
	EXPECT_EQ(TunedEyeExtent(Tuning("legacy"), 960, 1080, 4096, 4096).width, 960u);
	const auto capped = TunedEyeExtent(Tuning("quality"), 3000, 3300, 4096, 4096);
	EXPECT_LE(capped.width, 4096u);
	EXPECT_LE(capped.height, 4096u);
	EXPECT_EQ(TunedEyeExtent(Tuning("balanced"), 0, 1080, 4096, 4096).width, 0u);
}

TEST(EyeExtent, ChangeMustBeSeenTwice)
{
	ExtentDebouncer debouncer;
	EXPECT_FALSE(debouncer.Sample({1800, 1980}));
	EXPECT_TRUE(debouncer.Sample({1800, 1980}));
	EXPECT_FALSE(debouncer.Sample({1260, 1388}));
	EXPECT_FALSE(debouncer.Sample({0, 0}));
	EXPECT_FALSE(debouncer.Sample({0, 0}));
}
TEST(Hands, GuestRayFollowsTheAimPose)
{
	using namespace mocktail::vr::pose;
	auto sample = Head();
	auto & hand = sample.hands[0];
	const Quat aim = QuatMultiply({0, std::sin(.3f), 0, std::cos(.3f)},
	                              {std::sin(-.2f), 0, 0, std::cos(-.2f)});
	hand.aim_orientation[0] = aim.x;
	hand.aim_orientation[1] = aim.y;
	hand.aim_orientation[2] = aim.z;
	hand.aim_orientation[3] = aim.w;
	AlignHandsToAim(sample, 20);
	const float guest_half = -20 * kPi / 360;
	const Quat guest = QuatMultiply({hand.grip_orientation[0], hand.grip_orientation[1],
	                                 hand.grip_orientation[2], hand.grip_orientation[3]},
	                                {std::sin(guest_half), 0, 0, std::cos(guest_half)});
	const auto wanted = QuatRotate(aim, {0, 0, -1});
	const auto drawn = QuatRotate(guest, {0, 0, -1});
	EXPECT_NEAR(drawn.x, wanted.x, .0001);
	EXPECT_NEAR(drawn.y, wanted.y, .0001);
	EXPECT_NEAR(drawn.z, wanted.z, .0001);
}

TEST(Hands, WithoutAimTheGripStays)
{
	auto sample = Head();
	sample.hands[0].aim_valid = false;
	const float before = sample.hands[0].grip_orientation[3];
	AlignHandsToAim(sample, 20);
	EXPECT_FLOAT_EQ(sample.hands[0].grip_orientation[3], before);
}

TEST(TextInputIpc, EncodesWireHeaderMatchingSnailLocalIpc)
{
	const auto open = EncodeTextInputOpen(7, true, false, "hola");
	ASSERT_EQ(open.size(), kTextInputHeaderBytes + 4);
	EXPECT_EQ(std::memcmp(open.data(), "SXTI", 4), 0);
	EXPECT_EQ(open[4], 1);
	EXPECT_EQ(open[5], 1); // kKindOpen
	EXPECT_EQ(open[6], 1); // multiline
	EXPECT_EQ(open[8], 7);
	EXPECT_EQ(open[12], 4);
	EXPECT_EQ(std::memcmp(open.data() + kTextInputHeaderBytes, "hola", 4), 0);

	// Password mode strips initial text on the wire.
	const auto pwd = EncodeTextInputOpen(8, false, true, "secret");
	ASSERT_EQ(pwd.size(), kTextInputHeaderBytes);
	EXPECT_EQ(pwd[6], 2); // password
	EXPECT_EQ(pwd[12], 0);

	// UTF-8 clamping never splits a multibyte sequence.
	EXPECT_EQ(ClampUtf8("a\xc3\xb1z", 2), "a");
	EXPECT_EQ(ClampUtf8("a\xc3\xb1z", 3), "a\xc3\xb1");
}

TEST(TextInputIpc, RoundTripsOverUnixSocket)
{
	const std::string sock_path =
	    "/tmp/snailxr-roblox-ti-test-" + std::to_string(::getpid()) + ".sock";
	::unlink(sock_path.c_str());

	const int srv = ::socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
	ASSERT_GE(srv, 0);
	struct sockaddr_un addr {};
	addr.sun_family = AF_UNIX;
	std::strncpy(addr.sun_path, sock_path.c_str(), sizeof(addr.sun_path) - 1);
	ASSERT_EQ(::bind(srv, reinterpret_cast<struct sockaddr*>(&addr), sizeof(addr)), 0);
	ASSERT_EQ(::listen(srv, 2), 0);

	TextInputIpcClient client(sock_path);
	client.SendOpen(42, false, false, "hi");
	EXPECT_TRUE(client.connected());

	const int conn = ::accept4(srv, nullptr, nullptr, SOCK_NONBLOCK | SOCK_CLOEXEC);
	ASSERT_GE(conn, 0);

	std::uint8_t received[64]{};
	const ssize_t n = ::recv(conn, received, sizeof(received), 0);
	ASSERT_EQ(n, static_cast<ssize_t>(kTextInputHeaderBytes + 2));
	EXPECT_EQ(std::memcmp(received, "SXTI", 4), 0);
	EXPECT_EQ(received[5], 1);
	EXPECT_EQ(received[8], 42);

	// Send an Insert ("ñ") and Submit back to the client.
	const std::vector<std::uint8_t> insert_frame = {
	    'S', 'X', 'T', 'I', 1, 16, 0, 0, 42, 0, 0, 0, 2, 0, 0xc3, 0xb1};
	const std::vector<std::uint8_t> submit_frame = {
	    'S', 'X', 'T', 'I', 1, 18, 0, 0, 42, 0, 0, 0, 0, 0};
	ASSERT_EQ(::send(conn, insert_frame.data(), insert_frame.size(), 0),
	          static_cast<ssize_t>(insert_frame.size()));
	ASSERT_EQ(::send(conn, submit_frame.data(), submit_frame.size(), 0),
	          static_cast<ssize_t>(submit_frame.size()));

	std::vector<TextInputIncoming> events;
	client.Poll([&](const TextInputIncoming& ev) { events.push_back(ev); });
	ASSERT_EQ(events.size(), 2u);
	EXPECT_EQ(events[0].session_id, 42u);
	EXPECT_EQ(events[0].action, TextInputAction::kInsert);
	EXPECT_EQ(events[0].text, "\xc3\xb1");
	EXPECT_EQ(events[1].action, TextInputAction::kSubmit);

	::close(conn);
	::close(srv);
	::unlink(sock_path.c_str());
}
} // namespace
