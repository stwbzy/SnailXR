#include <cassert>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <openvr/openvr.h>
#include <sstream>
#include <string>
#include <thread>
#include <vector>
#include <vulkan/vulkan.h>

#include "vk_probe.hpp"

extern "C" void verify_capi_fntables(void);

int main(int argc, char **argv) {
    assert(vr::VR_IsHmdPresent());

    vr::EVRInitError err = vr::VRInitError_None;
    vr::IVRSystem *sys = vr::VR_Init(&err, vr::VRApplication_Scene);
    assert(err == vr::VRInitError_None && sys != nullptr);

    vr::IVRCompositor *comp = vr::VRCompositor();
    vr::IVRInput *input = vr::VRInput();
    vr::IVRSettings *settings = vr::VRSettings();
    vr::IVRChaperone *chaperone = vr::VRChaperone();
    vr::IVROverlay *overlay = vr::VROverlay();
    vr::IVRApplications *apps = vr::VRApplications();
    vr::IVRRenderModels *models = vr::VRRenderModels();
    assert(comp && input && settings && chaperone && overlay && apps && models);

    // Verify flat C FnTables dispatched through libopenvr_api.so.
    verify_capi_fntables();

    // Verify historical + current C++ interface retrieval & value-return ABI calls.
    for (const char *iface : {
             "IVRSystem_019", "IVRSystem_022", "IVRSystem_026",
             "IVRCompositor_022", "IVRCompositor_027", "IVRCompositor_028", "IVRCompositor_029",
             "IVRInput_005", "IVRInput_007", "IVRInput_010", "IVRInput_011", "IVRInput_012",
             "IVRSettings_002", "IVRSettings_003",
             "IVRChaperone_003", "IVRChaperone_004",
             "IVRApplications_007", "IVRApplications_008",
             "IVROverlay_025", "IVROverlay_026", "IVROverlay_027", "IVROverlay_028", "IVROverlay_029",
             "IVRRenderModels_005", "IVRRenderModels_006",
             "IVRExtendedDisplay_001"}) {
        vr::EVRInitError gerr = vr::VRInitError_Unknown;
        void *p = vr::VR_GetGenericInterface(iface, &gerr);
        if (gerr != vr::VRInitError_None || p == nullptr) {
            std::fprintf(stderr, "Failed loading %s: err=%d\n", iface, (int)gerr);
            return 2;
        }
    }

    uint32_t eyeW = 0, eyeH = 0;
    sys->GetRecommendedRenderTargetSize(&eyeW, &eyeH);
    assert(eyeW == 640 && eyeH == 360);

    // SysV AMD64 hidden sret & small-struct returns:
    vr::HmdMatrix44_t projL = sys->GetProjectionMatrix(vr::Eye_Left, 0.1f, 100.0f);
    assert(std::isfinite(projL.m[0][0]) && std::abs(projL.m[3][2] + 1.0f) < 1e-4f);
    vr::HmdMatrix34_t e2hR = sys->GetEyeToHeadTransform(vr::Eye_Right);
    assert(e2hR.m[0][3] > 0.02f && e2hR.m[0][3] < 0.05f);
    vr::HiddenAreaMesh_t ham = sys->GetHiddenAreaMesh(vr::Eye_Left, vr::k_eHiddenAreaMesh_Standard);
    assert(ham.unTriangleCount == 0 && ham.pVertexData == nullptr);

    char model[128] = {0};
    vr::ETrackedPropertyError perr = vr::TrackedProp_Success;
    uint32_t len = sys->GetStringTrackedDeviceProperty(0, vr::Prop_TrackingSystemName_String, model, sizeof(model), &perr);
    assert(perr == vr::TrackedProp_Success && len > 0 && std::string(model) == "oculus");

    char playback[128] = {0};
    len = sys->GetStringTrackedDeviceProperty(0, vr::Prop_Audio_DefaultPlaybackDeviceId_String, playback, sizeof(playback), &perr);
    assert(perr == vr::TrackedProp_Success && len > 0 && std::string(playback) == "snailXR (Audio)");

    char recording[128] = {0};
    len = sys->GetStringTrackedDeviceProperty(0, vr::Prop_Audio_DefaultRecordingDeviceId_String, recording, sizeof(recording), &perr);
    assert(perr == vr::TrackedProp_Success && len > 0 && std::string(recording) == "snailXR (Microphone)");

    float sx = 0.0f, sz = 0.0f;
    assert(chaperone->GetPlayAreaSize(&sx, &sz) && sx > 1.0f && sz > 1.0f);

    // Wait briefly for live pose sample over Canal A, then validate WaitGetPoses + IVRInput.
    vr::TrackedDevicePose_t renderPoses[vr::k_unMaxTrackedDeviceCount]{};
    vr::TrackedDevicePose_t gamePoses[vr::k_unMaxTrackedDeviceCount]{};
    bool got_live_pose = false;
    for (int i = 0; i < 80; ++i) {
        assert(comp->WaitGetPoses(renderPoses, vr::k_unMaxTrackedDeviceCount, gamePoses, vr::k_unMaxTrackedDeviceCount) == vr::VRCompositorError_None);
        if (renderPoses[0].bPoseIsValid &&
            std::abs(renderPoses[0].mDeviceToAbsoluteTracking.m[0][3] - 0.25f) < 0.02f) {
            got_live_pose = true;
            break;
        }
        std::this_thread::sleep_for(std::chrono::milliseconds(5));
    }
    assert(got_live_pose);

    vr::VRControllerState_t cstate{};
    assert(sys->GetControllerState(1, &cstate, sizeof(cstate)));
    assert(cstate.rAxis[1].x > 0.8f); // Left trigger pushed by test server

    if (argc >= 2) {
        assert(input->SetActionManifestPath(argv[1]) == vr::VRInputError_None);
        vr::VRActionSetHandle_t mainSet = 0;
        vr::VRActionHandle_t fireAct = 0, trigValAct = 0, stickAct = 0, poseAct = 0, hapAct = 0;
        assert(input->GetActionSetHandle("/actions/main", &mainSet) == vr::VRInputError_None && mainSet != 0);
        assert(input->GetActionHandle("/actions/main/in/Fire", &fireAct) == vr::VRInputError_None && fireAct != 0);
        assert(input->GetActionHandle("/actions/main/in/Pull", &trigValAct) == vr::VRInputError_None && trigValAct != 0);
        assert(input->GetActionHandle("/actions/main/in/Move", &stickAct) == vr::VRInputError_None && stickAct != 0);
        assert(input->GetActionHandle("/actions/main/in/LeftPose", &poseAct) == vr::VRInputError_None && poseAct != 0);
        assert(input->GetActionHandle("/actions/main/out/Haptic", &hapAct) == vr::VRInputError_None && hapAct != 0);

        vr::VRActiveActionSet_t active{};
        active.ulActionSet = mainSet;
        assert(input->UpdateActionState(&active, sizeof(active), 1) == vr::VRInputError_None);

        vr::InputDigitalActionData_t dig{};
        assert(input->GetDigitalActionData(fireAct, &dig, sizeof(dig), vr::k_ulInvalidInputValueHandle) == vr::VRInputError_None);
        assert(dig.bActive && dig.bState);

        vr::InputAnalogActionData_t ana{};
        assert(input->GetAnalogActionData(trigValAct, &ana, sizeof(ana), vr::k_ulInvalidInputValueHandle) == vr::VRInputError_None);
        assert(ana.bActive && ana.x > 0.8f);

        vr::InputAnalogActionData_t mv{};
        assert(input->GetAnalogActionData(stickAct, &mv, sizeof(mv), vr::k_ulInvalidInputValueHandle) == vr::VRInputError_None);
        assert(mv.bActive && mv.x > 0.35f && mv.y < -0.5f);

        vr::InputPoseActionData_t pa{};
        assert(input->GetPoseActionDataForNextFrame(poseAct, vr::TrackingUniverseStanding, &pa, sizeof(pa), vr::k_ulInvalidInputValueHandle) == vr::VRInputError_None);
        assert(pa.bActive && pa.pose.bPoseIsValid);

        assert(input->TriggerHapticVibrationAction(hapAct, 0.0f, 0.05f, 160.0f, 0.7f, vr::k_ulInvalidInputValueHandle) == vr::VRInputError_None);
    }

    // Create headless Vulkan instance/device enabling exact OpenVR required device extensions.
    VkApplicationInfo appInfo{};
    appInfo.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO;
    appInfo.pApplicationName = "snailxr-abi-probe";
    appInfo.apiVersion = VK_API_VERSION_1_1;

    char instExtBuf[1024] = {0};
    uint32_t instExtLen = comp->GetVulkanInstanceExtensionsRequired(instExtBuf, sizeof(instExtBuf));
    assert(instExtLen > 0 && instExtLen < sizeof(instExtBuf));
    std::vector<std::string> instExtStrings;
    std::vector<const char *> instExtPtrs;
    {
        std::istringstream iss(instExtBuf);
        std::string tok;
        while (iss >> tok) {
            instExtStrings.push_back(tok);
        }
        for (const auto &s : instExtStrings) {
            instExtPtrs.push_back(s.c_str());
        }
    }

    VkInstanceCreateInfo instCi{};
    instCi.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO;
    instCi.pApplicationInfo = &appInfo;
    instCi.enabledExtensionCount = static_cast<uint32_t>(instExtPtrs.size());
    instCi.ppEnabledExtensionNames = instExtPtrs.data();
    VkInstance vkInst = VK_NULL_HANDLE;
    CHECK_VK(vkCreateInstance(&instCi, nullptr, &vkInst));

    uint32_t pdCount = 0;
    CHECK_VK(vkEnumeratePhysicalDevices(vkInst, &pdCount, nullptr));
    assert(pdCount > 0);
    std::vector<VkPhysicalDevice> pds(pdCount);
    CHECK_VK(vkEnumeratePhysicalDevices(vkInst, &pdCount, pds.data()));
    VkPhysicalDevice phys = pds[0];

    char devExtBuf[1024] = {0};
    uint32_t devExtReq = comp->GetVulkanDeviceExtensionsRequired(phys, devExtBuf, sizeof(devExtBuf));
    assert(devExtReq > 0 && devExtReq < sizeof(devExtBuf));
    std::vector<std::string> devExtStrings;
    std::vector<const char *> devExtPtrs;
    std::istringstream iss(devExtBuf);
    std::string tok;
    while (iss >> tok) {
        devExtStrings.push_back(tok);
    }
    for (const auto &s : devExtStrings) {
        devExtPtrs.push_back(s.c_str());
    }

    uint32_t qfCount = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(phys, &qfCount, nullptr);
    std::vector<VkQueueFamilyProperties> qfs(qfCount);
    vkGetPhysicalDeviceQueueFamilyProperties(phys, &qfCount, qfs.data());
    uint32_t qfIdx = 0;
    for (uint32_t i = 0; i < qfCount; ++i) {
        if (qfs[i].queueFlags & VK_QUEUE_GRAPHICS_BIT) {
            qfIdx = i;
            break;
        }
    }

    float prio = 1.0f;
    VkDeviceQueueCreateInfo qci{};
    qci.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO;
    qci.queueFamilyIndex = qfIdx;
    qci.queueCount = 1;
    qci.pQueuePriorities = &prio;

    VkDeviceCreateInfo dci{};
    dci.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO;
    dci.queueCreateInfoCount = 1;
    dci.pQueueCreateInfos = &qci;
    dci.enabledExtensionCount = (uint32_t)devExtPtrs.size();
    dci.ppEnabledExtensionNames = devExtPtrs.data();
    VkDevice vkDev = VK_NULL_HANDLE;
    CHECK_VK(vkCreateDevice(phys, &dci, nullptr, &vkDev));

    VkQueue vkQueue = VK_NULL_HANDLE;
    vkGetDeviceQueue(vkDev, qfIdx, 0, &vkQueue);

    VkPhysicalDeviceMemoryProperties memProps{};
    vkGetPhysicalDeviceMemoryProperties(phys, &memProps);

    VkCommandPoolCreateInfo cpci{};
    cpci.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO;
    cpci.queueFamilyIndex = qfIdx;
    VkCommandPool cmdPool = VK_NULL_HANDLE;
    CHECK_VK(vkCreateCommandPool(vkDev, &cpci, nullptr, &cmdPool));

    // Phase 1: submit 3 frames at initial 640x360 (Red L / Blue R)
    EyeTarget left = create_and_clear_eye(vkDev, memProps, cmdPool, vkQueue, 640, 360, 0.85f, 0.15f, 0.10f);
    EyeTarget right = create_and_clear_eye(vkDev, memProps, cmdPool, vkQueue, 640, 360, 0.10f, 0.25f, 0.90f);

    for (int f = 0; f < 3; ++f) {
        assert(comp->WaitGetPoses(renderPoses, 64, gamePoses, 64) == vr::VRCompositorError_None);
        vr::VRVulkanTextureData_t vkL{(uint64_t)left.image, vkDev, phys, vkInst, vkQueue, qfIdx, 640, 360, VK_FORMAT_R8G8B8A8_UNORM, 1};
        vr::VRVulkanTextureData_t vkR{(uint64_t)right.image, vkDev, phys, vkInst, vkQueue, qfIdx, 640, 360, VK_FORMAT_R8G8B8A8_UNORM, 1};
        vr::Texture_t tL{&vkL, vr::TextureType_Vulkan, vr::ColorSpace_Gamma};
        vr::Texture_t tR{&vkR, vr::TextureType_Vulkan, vr::ColorSpace_Gamma};
        assert(comp->Submit(vr::Eye_Left, &tL) == vr::VRCompositorError_None);
        assert(comp->Submit(vr::Eye_Right, &tR) == vr::VRCompositorError_None);
        comp->PostPresentHandoff();
    }

    // Wait for dynamic ServerFrameFeedbackMsg updating recommended target size to 1280x720 without restarting OpenVR.
    bool resized = false;
    for (int wait = 0; wait < 200; ++wait) {
        sys->GetRecommendedRenderTargetSize(&eyeW, &eyeH);
        if (eyeW == 1280 && eyeH == 720) {
            resized = true;
            break;
        }
        std::this_thread::sleep_for(std::chrono::milliseconds(10));
    }
    assert(resized);

    destroy_eye(vkDev, left);
    destroy_eye(vkDev, right);

    // Phase 2: submit 5 frames at dynamically reconfigured 1280x720 (Green L / Yellow R).
    // `resize_settle` (MB-3) skips the first 2 frames at the new size, leaving 3 encoded frames.
    left = create_and_clear_eye(vkDev, memProps, cmdPool, vkQueue, 1280, 720, 0.15f, 0.85f, 0.20f);
    right = create_and_clear_eye(vkDev, memProps, cmdPool, vkQueue, 1280, 720, 0.90f, 0.80f, 0.10f);

    for (int f = 0; f < 5; ++f) {
        assert(comp->WaitGetPoses(renderPoses, 64, gamePoses, 64) == vr::VRCompositorError_None);
        vr::VRVulkanTextureData_t vkL{(uint64_t)left.image, vkDev, phys, vkInst, vkQueue, qfIdx, 1280, 720, VK_FORMAT_R8G8B8A8_UNORM, 1};
        vr::VRVulkanTextureData_t vkR{(uint64_t)right.image, vkDev, phys, vkInst, vkQueue, qfIdx, 1280, 720, VK_FORMAT_R8G8B8A8_UNORM, 1};
        vr::Texture_t tL{&vkL, vr::TextureType_Vulkan, vr::ColorSpace_Gamma};
        vr::Texture_t tR{&vkR, vr::TextureType_Vulkan, vr::ColorSpace_Gamma};
        assert(comp->Submit(vr::Eye_Left, &tL) == vr::VRCompositorError_None);
        assert(comp->Submit(vr::Eye_Right, &tR) == vr::VRCompositorError_None);
        comp->PostPresentHandoff();
    }

    // Give IPC frame worker a brief beat to drain the final frames before VR_Shutdown closes workers.
    std::this_thread::sleep_for(std::chrono::milliseconds(50));

    // Tear down OpenVR runtime BEFORE destroying app's Vulkan device/instance so
    // `vrclient.so` can cleanly wait/destroy exported Vulkan resources on exit.
    vr::VR_Shutdown();

    destroy_eye(vkDev, left);
    destroy_eye(vkDev, right);
    vkDestroyCommandPool(vkDev, cmdPool, nullptr);
    vkDestroyDevice(vkDev, nullptr);
    vkDestroyInstance(vkInst, nullptr);
    return 0;
}
