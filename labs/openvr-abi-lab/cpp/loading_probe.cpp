// A native Vulkan "game" that shows a scene, loads a level the way games do, and comes back.
// The steps follow SteamVR_LoadLevel.cs from Valve's Unity plugin (BSD-3-Clause), the public
// reference for loading through the compositor.
//
//   loading_probe sky|grid|color|frozen|hitch|vrchat|seated
//
// `frozen` stops with nothing on screen but the scene, `hitch` with a panel over it.
//
// Prints "phase NAME MONOTONIC_NS" as each step starts, so the recorded video can be matched,
// and "panel U V": where the panel's centre belongs in the left eye.

#include <chrono>
#include <cmath>
#include <cstring>
#include <ctime>
#include <openvr/openvr.h>
#include <sstream>
#include <string>
#include <thread>
#include <vector>

#include "vk_probe.hpp"

#define REQUIRE(cond)                                                                              \
    do {                                                                                           \
        if (!(cond)) {                                                                             \
            std::fprintf(stderr, "loading_probe: %s failed at line %d\n", #cond, __LINE__);        \
            std::exit(3);                                                                          \
        }                                                                                          \
    } while (0)

static const float kFade = 0.4f;
static const uint32_t kSize = 256;

static void phase(const char *name) {
    timespec t{};
    clock_gettime(CLOCK_MONOTONIC, &t);
    std::printf("phase %s %lld\n", name, (long long)t.tv_sec * 1000000000LL + t.tv_nsec);
    std::fflush(stdout);
}

struct Game {
    VkInstance instance = VK_NULL_HANDLE;
    VkPhysicalDevice phys = VK_NULL_HANDLE;
    VkDevice dev = VK_NULL_HANDLE;
    VkQueue queue = VK_NULL_HANDLE;
    uint32_t family = 0;
    VkPhysicalDeviceMemoryProperties mem{};
    VkCommandPool pool = VK_NULL_HANDLE;
    vr::TrackedDevicePose_t poses[vr::k_unMaxTrackedDeviceCount]{};

    EyeTarget texture(float r, float g, float b) {
        return create_and_clear_eye(dev, mem, pool, queue, kSize, kSize, r, g, b);
    }

    vr::VRVulkanTextureData_t data(const EyeTarget &t) const {
        return {(uint64_t)t.image, dev, phys, instance, queue, family,
                t.width, t.height, VK_FORMAT_R8G8B8A8_UNORM, 1};
    }

    // Renders the scene for `seconds`, calling `each` with the elapsed fraction.
    template <typename F> void play(float seconds, const EyeTarget &scene, F each) {
        auto start = std::chrono::steady_clock::now();
        for (;;) {
            float t = std::chrono::duration<float>(std::chrono::steady_clock::now() - start).count();
            if (t >= seconds) {
                each(1.0f);
                return;
            }
            each(t / seconds);
            REQUIRE(vr::VRCompositor()->WaitGetPoses(poses, vr::k_unMaxTrackedDeviceCount, nullptr, 0) ==
                    vr::VRCompositorError_None);
            auto d = data(scene);
            vr::Texture_t tex{&d, vr::TextureType_Vulkan, vr::ColorSpace_Gamma};
            vr::VRCompositor()->Submit(vr::Eye_Left, &tex);
            vr::VRCompositor()->Submit(vr::Eye_Right, &tex);
            vr::VRCompositor()->PostPresentHandoff();
        }
    }
    void play(float seconds, const EyeTarget &scene) {
        play(seconds, scene, [](float) {});
    }
};

static std::vector<std::string> split(const char *text) {
    std::istringstream in(text);
    std::vector<std::string> out;
    for (std::string word; in >> word;) {
        out.push_back(word);
    }
    return out;
}

static std::vector<const char *> pointers(const std::vector<std::string> &names) {
    std::vector<const char *> out;
    for (const auto &n : names) {
        out.push_back(n.c_str());
    }
    return out;
}

static void open_vulkan(Game &g) {
    char buf[1024] = {0};
    vr::VRCompositor()->GetVulkanInstanceExtensionsRequired(buf, sizeof(buf));
    auto inst_names = split(buf);
    auto inst_ptrs = pointers(inst_names);
    VkApplicationInfo app{};
    app.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO;
    app.pApplicationName = "snailxr-loading-probe";
    app.apiVersion = VK_API_VERSION_1_1;
    VkInstanceCreateInfo ici{};
    ici.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO;
    ici.pApplicationInfo = &app;
    ici.enabledExtensionCount = (uint32_t)inst_ptrs.size();
    ici.ppEnabledExtensionNames = inst_ptrs.data();
    CHECK_VK(vkCreateInstance(&ici, nullptr, &g.instance));

    uint32_t count = 1;
    VkResult listed = vkEnumeratePhysicalDevices(g.instance, &count, &g.phys);
    REQUIRE((listed == VK_SUCCESS || listed == VK_INCOMPLETE) && count == 1);
    vkGetPhysicalDeviceMemoryProperties(g.phys, &g.mem);

    std::memset(buf, 0, sizeof(buf));
    vr::VRCompositor()->GetVulkanDeviceExtensionsRequired(g.phys, buf, sizeof(buf));
    auto dev_names = split(buf);
    auto dev_ptrs = pointers(dev_names);
    uint32_t families = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(g.phys, &families, nullptr);
    std::vector<VkQueueFamilyProperties> props(families);
    vkGetPhysicalDeviceQueueFamilyProperties(g.phys, &families, props.data());
    while (g.family < families && !(props[g.family].queueFlags & VK_QUEUE_GRAPHICS_BIT)) {
        ++g.family;
    }
    REQUIRE(g.family < families);
    float priority = 1.0f;
    VkDeviceQueueCreateInfo qci{};
    qci.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO;
    qci.queueFamilyIndex = g.family;
    qci.queueCount = 1;
    qci.pQueuePriorities = &priority;
    VkDeviceCreateInfo dci{};
    dci.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO;
    dci.queueCreateInfoCount = 1;
    dci.pQueueCreateInfos = &qci;
    dci.enabledExtensionCount = (uint32_t)dev_ptrs.size();
    dci.ppEnabledExtensionNames = dev_ptrs.data();
    CHECK_VK(vkCreateDevice(g.phys, &dci, nullptr, &g.dev));
    vkGetDeviceQueue(g.dev, g.family, 0, &g.queue);
    VkCommandPoolCreateInfo pci{};
    pci.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO;
    pci.queueFamilyIndex = g.family;
    CHECK_VK(vkCreateCommandPool(g.dev, &pci, nullptr, &g.pool));
}

// A panel facing the player, `distance` in front of the head the game was given.
static vr::HmdMatrix34_t in_front(const Game &g, float distance, float up) {
    const auto &head = g.poses[0].mDeviceToAbsoluteTracking.m;
    float fx = -head[0][2], fz = -head[2][2];
    float len = std::sqrt(fx * fx + fz * fz);
    fx /= len;
    fz /= len;
    vr::HmdMatrix34_t m{};
    m.m[0][0] = -fz;
    m.m[2][0] = fx;
    m.m[1][1] = 1.0f;
    m.m[0][2] = -fx;
    m.m[2][2] = -fz;
    m.m[0][3] = head[0][3] + fx * distance;
    m.m[1][3] = head[1][3] + up;
    m.m[2][3] = head[2][3] + fz * distance;
    return m;
}

// Prints where a point `distance` straight ahead of the head falls in the left eye.
static void print_panel_spot(float distance) {
    float l = 0, r = 0, t = 0, b = 0;
    vr::VRSystem()->GetProjectionRaw(vr::Eye_Left, &l, &r, &t, &b);
    const vr::HmdMatrix34_t to_head = vr::VRSystem()->GetEyeToHeadTransform(vr::Eye_Left);
    const auto &eye = to_head.m;
    float depth = distance + eye[2][3];
    // OpenVR's "bottom" is the upper edge.
    float u = (-eye[0][3] / depth - l) / (r - l);
    float v = (b + eye[1][3] / depth) / (b - t);
    std::printf("panel %f %f\n", u, v);
}

int main(int argc, char **argv) {
    REQUIRE(argc == 2);
    const std::string kind = argv[1];
    const bool sky = kind == "sky" || kind == "vrchat" || kind == "seated";
    const bool panels = kind != "frozen";

    vr::EVRInitError err = vr::VRInitError_None;
    vr::VR_Init(&err, vr::VRApplication_Scene);
    REQUIRE(err == vr::VRInitError_None);
    auto *comp = vr::VRCompositor();
    auto *overlay = vr::VROverlay();
    REQUIRE(comp && overlay);
    const auto space = kind == "seated" ? vr::TrackingUniverseSeated : vr::TrackingUniverseStanding;
    comp->SetTrackingSpace(space);

    Game g;
    open_vulkan(g);
    EyeTarget scene = g.texture(0.85f, 0.45f, 0.10f);
    EyeTarget panel_tex = g.texture(0.90f, 0.90f, 0.90f);
    std::vector<EyeTarget> faces;
    if (sky) {
        faces.push_back(g.texture(0.10f, 0.30f, 0.80f)); // front, the one in view
        for (int i = 1; i < 6; ++i) {
            faces.push_back(g.texture(0.75f, 0.10f, 0.10f));
        }
    }

    // Until the headset pose arrives.
    for (int i = 0; i < 200 && !g.poses[0].bPoseIsValid; ++i) {
        comp->WaitGetPoses(g.poses, vr::k_unMaxTrackedDeviceCount, nullptr, 0);
    }
    REQUIRE(g.poses[0].bPoseIsValid);

    print_panel_spot(2.0f);
    phase("scene");
    g.play(0.5f, scene);

    std::vector<vr::VROverlayHandle_t> shown;
    auto show = [&](const char *key, float up) {
        vr::VROverlayHandle_t h = vr::k_ulOverlayHandleInvalid;
        REQUIRE(overlay->CreateOverlay(key, key, &h) == vr::VROverlayError_None);
        overlay->ShowOverlay(h);
        overlay->SetOverlayAlpha(h, 0.0f);
        overlay->SetOverlayWidthInMeters(h, 1.0f);
        auto at = in_front(g, 2.0f, up);
        overlay->SetOverlayTransformAbsolute(h, space, &at);
        auto d = g.data(panel_tex);
        vr::Texture_t tex{&d, vr::TextureType_Vulkan, vr::ColorSpace_Auto};
        REQUIRE(overlay->SetOverlayTexture(h, &tex) == vr::VROverlayError_None);
        shown.push_back(h);
    };
    auto panels_alpha = [&](float a) {
        for (auto h : shown) {
            overlay->SetOverlayAlpha(h, a);
        }
    };

    phase("fade_out");
    if (sky) {
        std::vector<vr::VRVulkanTextureData_t> datas;
        for (const auto &f : faces) {
            datas.push_back(g.data(f));
        }
        std::vector<vr::Texture_t> texs;
        for (auto &d : datas) {
            texs.push_back({&d, vr::TextureType_Vulkan, vr::ColorSpace_Auto});
        }
        REQUIRE(comp->SetSkyboxOverride(texs.data(), 6) == vr::VRCompositorError_None);
    }
    if (panels) {
        show("probe.loading", 0.0f);
    }
    if (kind == "vrchat") {
        // Four panels at once, as VRChat does; three of them out of the measured spots.
        show("probe.text", -1.2f);
        show("probe.back", 40.0f);
        show("probe.backtext", 41.0f);
    }
    auto fade_in_panels = [&](float t) { panels_alpha(t); };
    if (kind == "vrchat") {
        comp->FadeGrid(0.0f, true);
        comp->SuspendRendering(true);
        g.play(kFade, scene, fade_in_panels);
    } else if (sky) {
        comp->FadeGrid(kFade, true);
        g.play(kFade, scene, fade_in_panels);
    } else if (kind == "grid") {
        comp->FadeToColor(0.0f, 0.05f, 0.35f, 0.15f, 1.0f, true);
        comp->FadeGrid(kFade, true);
        g.play(kFade, scene, fade_in_panels);
    } else if (kind == "color") {
        comp->FadeToColor(kFade, 0.05f, 0.35f, 0.15f, 1.0f, false);
        g.play(kFade + 0.1f, scene, fade_in_panels);
        comp->FadeGrid(0.0f, true);
    } else if (kind == "hitch") {
        g.play(kFade, scene, fade_in_panels);
    }

    phase("loading");
    if (kind == "vrchat") {
        g.play(1.2f, scene); // keeps submitting while it loads
    } else {
        // LoadScene blocks the main thread: no OpenVR call at all.
        std::this_thread::sleep_for(std::chrono::milliseconds(kind == "frozen" ? 2500 : 1200));
    }

    phase("fade_in");
    auto fade_out_panels = [&](float t) { panels_alpha(1.0f - t); };
    if (kind == "vrchat") {
        comp->SuspendRendering(false);
        comp->FadeGrid(0.0f, false);
        comp->ClearSkyboxOverride();
        panels_alpha(0.0f);
        g.play(kFade, scene);
    } else if (kind == "color") {
        comp->FadeGrid(0.0f, false);
        comp->FadeToColor(kFade, 0.0f, 0.0f, 0.0f, 0.0f, false);
        g.play(kFade, scene, fade_out_panels);
    } else if (kind == "hitch") {
        g.play(kFade, scene, fade_out_panels);
    } else if (kind != "frozen") {
        comp->FadeGrid(kFade, false);
        g.play(kFade, scene, fade_out_panels);
        if (sky) {
            comp->ClearSkyboxOverride();
        }
    }
    for (auto h : shown) {
        overlay->HideOverlay(h);
    }

    phase("back");
    g.play(0.5f, scene);
    phase("end");
    std::this_thread::sleep_for(std::chrono::milliseconds(50));

    vr::VR_Shutdown();
    vkDeviceWaitIdle(g.dev);
    for (auto &f : faces) {
        destroy_eye(g.dev, f);
    }
    destroy_eye(g.dev, panel_tex);
    destroy_eye(g.dev, scene);
    vkDestroyCommandPool(g.dev, g.pool, nullptr);
    vkDestroyDevice(g.dev, nullptr);
    vkDestroyInstance(g.instance, nullptr);
    return 0;
}
