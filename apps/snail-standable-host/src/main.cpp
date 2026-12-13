// Native Linux OpenVR driver host for Standable FBE (v3.1+).
// Loads `libsteam_api.so` + `driver_standable.so`, runs the OpenVR server frame
// loop out-of-process, and bridges HMD/controller/tracker poses over a Unix
// domain socket using SnailXR's SlimeVRDriver Protobuf v2 framing.

#include "openvr_driver.h"

#include <algorithm>
#include <array>
#include <atomic>
#include <cerrno>
#include <chrono>
#include <cmath>
#include <csignal>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <dlfcn.h>
#include <fcntl.h>
#include <fstream>
#include <map>
#include <mutex>
#include <poll.h>
#include <sstream>
#include <string>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>
#include <unordered_map>
#include <unordered_set>
#include <vector>

namespace {

constexpr int32_t kSlimeProtoVersion = 2;
constexpr int32_t kHmdTrackerId = 0;
constexpr int32_t kLeftCtrlTrackerId = 1;
constexpr int32_t kRightCtrlTrackerId = 2;

constexpr int32_t kSlimeStatusDisconnected = 0;
constexpr int32_t kSlimeStatusOk = 1;
constexpr int32_t kSlimeDataSourceFull = 3;

constexpr uint32_t kHmdIndex = 0;
constexpr uint32_t kLeftCtrlIndex = 1;
constexpr uint32_t kRightCtrlIndex = 2;
constexpr uint32_t kFirstDriverDeviceIndex = 3;
constexpr vr::DriverHandle_t kDriverContainerHandle = 1000;

static_assert(sizeof(vr::DriverPose_t) == 0x118, "DriverPose_t ABI size mismatch");

std::atomic<bool> g_stop{false};
bool g_trace = false;

void handle_signal(int /*sig*/) {
    g_stop.store(true, std::memory_order_release);
}

struct Vec3 {
    float x = 0.0f;
    float y = 0.0f;
    float z = 0.0f;
};

struct Quat {
    float x = 0.0f;
    float y = 0.0f;
    float z = 0.0f;
    float w = 1.0f;
};

struct InputPose {
    bool connected = false;
    bool valid = false;
    Vec3 pos;
    Quat rot;
    Vec3 vel;
};

vr::DriverPose_t make_driver_pose(const InputPose& p) {
    vr::DriverPose_t dp{};
    dp.qWorldFromDriverRotation = {1.0, 0.0, 0.0, 0.0};
    dp.qDriverFromHeadRotation = {1.0, 0.0, 0.0, 0.0};
    dp.deviceIsConnected = p.connected;
    dp.poseIsValid = p.connected && p.valid;
    dp.result = dp.poseIsValid ? vr::TrackingResult_Running_OK : vr::TrackingResult_Uninitialized;
    if (dp.poseIsValid) {
        dp.vecPosition[0] = p.pos.x;
        dp.vecPosition[1] = p.pos.y;
        dp.vecPosition[2] = p.pos.z;
        dp.qRotation = {p.rot.w, p.rot.x, p.rot.y, p.rot.z};
        dp.vecVelocity[0] = p.vel.x;
        dp.vecVelocity[1] = p.vel.y;
        dp.vecVelocity[2] = p.vel.z;
    } else {
        dp.qRotation = {1.0, 0.0, 0.0, 0.0};
    }
    return dp;
}

__attribute__((noinline))
void push_pose_through_vtable(vr::IVRServerDriverHost* host,
                              uint32_t device_idx,
                              const vr::DriverPose_t& pose) {
    host->TrackedDevicePoseUpdated(device_idx, pose, sizeof(vr::DriverPose_t));
}

bool mkdir_p(const std::string& path) {
    if (path.empty()) return false;
    std::string cur;
    if (path[0] == '/') cur.push_back('/');
    size_t i = (path[0] == '/') ? 1 : 0;
    while (i <= path.size()) {
        size_t slash = path.find('/', i);
        std::string part = (slash == std::string::npos) ? path.substr(i) : path.substr(i, slash - i);
        if (!part.empty()) {
            if (!cur.empty() && cur.back() != '/') cur.push_back('/');
            cur += part;
            if (::mkdir(cur.c_str(), 0755) != 0 && errno != EEXIST) {
                return false;
            }
        }
        if (slash == std::string::npos) break;
        i = slash + 1;
    }
    return true;
}

std::string parse_first_config_dir_from_vrpath(const std::string& vrpath_file) {
    std::ifstream in(vrpath_file);
    if (!in) return {};
    std::ostringstream ss;
    ss << in.rdbuf();
    const std::string json = ss.str();
    size_t key = json.find("\"config\"");
    if (key == std::string::npos) return {};
    size_t colon = json.find(':', key + 8);
    if (colon == std::string::npos) return {};
    size_t lbrack = json.find('[', colon + 1);
    if (lbrack == std::string::npos) return {};
    size_t rbrack = json.find(']', lbrack + 1);
    if (rbrack == std::string::npos) return {};
    size_t q1 = json.find('"', lbrack + 1);
    if (q1 == std::string::npos || q1 >= rbrack) return {};
    std::string dir;
    for (size_t i = q1 + 1; i < rbrack; ++i) {
        char c = json[i];
        if (c == '"') return dir;
        if (c == '\\' && i + 1 < rbrack) {
            dir.push_back(json[++i]);
        } else {
            dir.push_back(c);
        }
    }
    return {};
}

void ensure_chaperone_file() {
    const char* home = std::getenv("HOME");
    std::string cfg_home;
    if (const char* xdg_cfg = std::getenv("XDG_CONFIG_HOME"); xdg_cfg && xdg_cfg[0] != '\0') {
        cfg_home = xdg_cfg;
    } else if (home && home[0] != '\0') {
        cfg_home = std::string(home) + "/.config";
    }

    std::string data_home;
    if (const char* xdg_data = std::getenv("XDG_DATA_HOME"); xdg_data && xdg_data[0] != '\0') {
        data_home = xdg_data;
    } else if (home && home[0] != '\0') {
        data_home = std::string(home) + "/.local/share";
    }

    std::string cfg_dir;
    if (!cfg_home.empty()) {
        cfg_dir = parse_first_config_dir_from_vrpath(cfg_home + "/openvr/openvrpaths.vrpath");
    }
    if (cfg_dir.empty() && !data_home.empty()) {
        cfg_dir = data_home + "/snailxr/openvr-config";
    }
    if (cfg_dir.empty()) {
        return;
    }

    const std::string chap_path = cfg_dir + "/chaperone_info.vrchap";
    struct stat st{};
    if (::stat(chap_path.c_str(), &st) == 0 && st.st_size > 0) {
        return;
    }
    if (!mkdir_p(cfg_dir)) {
        std::fprintf(stderr, "snail-standable-host: failed to create config dir %s\n", cfg_dir.c_str());
        return;
    }
    std::ofstream out(chap_path, std::ios::binary | std::ios::trunc);
    if (!out) {
        std::fprintf(stderr, "snail-standable-host: failed to write %s\n", chap_path.c_str());
        return;
    }
    out << "{\n"
           "   \"universes\" : [\n"
           "      {\n"
           "         \"standing\" : {\n"
           "            \"translation\" : [ 0.0, 0.0, 0.0 ],\n"
           "            \"yaw\" : 0.0\n"
           "         },\n"
           "         \"universeID\" : \"1\"\n"
           "      }\n"
           "   ],\n"
           "   \"version\" : 5\n"
           "}\n";
}

Quat normalize_quat(double x, double y, double z, double w) {
    if (!std::isfinite(x) || !std::isfinite(y) || !std::isfinite(z) || !std::isfinite(w)) {
        return {0.0f, 0.0f, 0.0f, 1.0f};
    }
    double n2 = x * x + y * y + z * z + w * w;
    if (n2 <= 1e-12) {
        return {0.0f, 0.0f, 0.0f, 1.0f};
    }
    double inv = 1.0 / std::sqrt(n2);
    return {
        static_cast<float>(x * inv),
        static_cast<float>(y * inv),
        static_cast<float>(z * inv),
        static_cast<float>(w * inv),
    };
}

vr::HmdQuaternion_t quat_mul(const vr::HmdQuaternion_t& a, const vr::HmdQuaternion_t& b) {
    return {
        a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z,
        a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
        a.w * b.y - a.x * b.z + a.y * b.w + a.z * b.x,
        a.w * b.z + a.x * b.y - a.y * b.x + a.z * b.w,
    };
}

std::array<double, 3> quat_rotate_vec(const vr::HmdQuaternion_t& q, const double v[3]) {
    const double tx = 2.0 * (q.y * v[2] - q.z * v[1]);
    const double ty = 2.0 * (q.z * v[0] - q.x * v[2]);
    const double tz = 2.0 * (q.x * v[1] - q.y * v[0]);
    return {
        v[0] + q.w * tx + (q.y * tz - q.z * ty),
        v[1] + q.w * ty + (q.z * tx - q.x * tz),
        v[2] + q.w * tz + (q.x * ty - q.y * tx),
    };
}

// OpenVR HmdMatrix34_t is row-major: m[row][col], matching DirectX/Valve convention.
void pose_to_hmd_matrix34(const InputPose& p, vr::HmdMatrix34_t& out) {
    const Quat q = normalize_quat(p.rot.x, p.rot.y, p.rot.z, p.rot.w);
    const float xx = q.x * q.x;
    const float yy = q.y * q.y;
    const float zz = q.z * q.z;
    const float xy = q.x * q.y;
    const float xz = q.x * q.z;
    const float yz = q.y * q.z;
    const float wx = q.w * q.x;
    const float wy = q.w * q.y;
    const float wz = q.w * q.z;

    out.m[0][0] = 1.0f - 2.0f * (yy + zz);
    out.m[0][1] = 2.0f * (xy - wz);
    out.m[0][2] = 2.0f * (xz + wy);
    out.m[0][3] = p.pos.x;

    out.m[1][0] = 2.0f * (xy + wz);
    out.m[1][1] = 1.0f - 2.0f * (xx + zz);
    out.m[1][2] = 2.0f * (yz - wx);
    out.m[1][3] = p.pos.y;

    out.m[2][0] = 2.0f * (xz - wy);
    out.m[2][1] = 2.0f * (yz + wx);
    out.m[2][2] = 1.0f - 2.0f * (xx + yy);
    out.m[2][3] = p.pos.z;
}

int32_t map_standable_serial_to_slime_role(const std::string& serial) {
    if (serial == "Hips") return 1;        // WAIST
    if (serial == "Foot Left") return 2;   // LEFT_FOOT
    if (serial == "Foot Right") return 3;  // RIGHT_FOOT
    if (serial == "Chest") return 4;       // CHEST
    if (serial == "Knee Left") return 5;   // LEFT_KNEE
    if (serial == "Knee Right") return 6;  // RIGHT_KNEE
    if (serial == "Elbow Left") return 7;  // LEFT_ELBOW
    if (serial == "Elbow Right") return 8; // RIGHT_ELBOW
    return 0;
}

int32_t map_controller_type_to_slime_role(const std::string& ctype) {
    if (ctype == "vive_tracker_waist") return 1;
    if (ctype == "vive_tracker_left_foot") return 2;
    if (ctype == "vive_tracker_right_foot") return 3;
    if (ctype == "vive_tracker_chest") return 4;
    if (ctype == "vive_tracker_left_knee") return 5;
    if (ctype == "vive_tracker_right_knee") return 6;
    if (ctype == "vive_tracker_left_elbow") return 7;
    if (ctype == "vive_tracker_right_elbow") return 8;
    return 0;
}

// --- Minimal Protobuf3 wire codec matching SnailXR `slimevr.rs` ---

class ProtoWriter {
public:
    void write_varint(uint64_t v) {
        for (;;) {
            uint8_t byte = static_cast<uint8_t>(v & 0x7fu);
            v >>= 7;
            if (v == 0) {
                buf_.push_back(byte);
                break;
            }
            buf_.push_back(static_cast<uint8_t>(byte | 0x80u));
        }
    }

    void write_tag(uint32_t field, uint8_t wire_type) {
        write_varint(static_cast<uint64_t>((field << 3) | wire_type));
    }

    void write_i32(uint32_t field, int32_t v) {
        write_tag(field, 0);
        write_varint(static_cast<uint64_t>(static_cast<int64_t>(v)));
    }

    void write_f32(uint32_t field, float v) {
        write_tag(field, 5);
        uint8_t raw[4];
        std::memcpy(raw, &v, 4);
        buf_.insert(buf_.end(), raw, raw + 4);
    }

    void write_str(uint32_t field, const std::string& s) {
        write_tag(field, 2);
        write_varint(s.size());
        buf_.insert(buf_.end(), s.begin(), s.end());
    }

    void write_submessage(uint32_t field, const std::vector<uint8_t>& inner) {
        write_tag(field, 2);
        write_varint(inner.size());
        buf_.insert(buf_.end(), inner.begin(), inner.end());
    }

    std::vector<uint8_t> into_framed_packet() const {
        uint32_t total = static_cast<uint32_t>(4 + buf_.size());
        std::vector<uint8_t> out(total);
        std::memcpy(out.data(), &total, 4); // little-endian host (x86_64/arm64)
        if (!buf_.empty()) {
            std::memcpy(out.data() + 4, buf_.data(), buf_.size());
        }
        return out;
    }

    const std::vector<uint8_t>& data() const { return buf_; }

private:
    std::vector<uint8_t> buf_;
};

std::vector<uint8_t> wrap_envelope(uint32_t oneof_field, const ProtoWriter& inner) {
    ProtoWriter env;
    env.write_submessage(oneof_field, inner.data());
    return env.into_framed_packet();
}

std::vector<uint8_t> encode_version(int32_t version) {
    ProtoWriter msg;
    msg.write_i32(1, version);
    return wrap_envelope(6, msg);
}

std::vector<uint8_t> encode_tracker_added(int32_t tracker_id,
                                          const std::string& serial,
                                          const std::string& name,
                                          int32_t role,
                                          const std::string& manufacturer) {
    ProtoWriter msg;
    msg.write_i32(1, tracker_id);
    msg.write_str(2, serial);
    msg.write_str(3, name);
    msg.write_i32(4, role);
    msg.write_str(5, manufacturer);
    return wrap_envelope(3, msg);
}

std::vector<uint8_t> encode_tracker_status(int32_t tracker_id, int32_t status) {
    ProtoWriter msg;
    msg.write_i32(1, tracker_id);
    msg.write_i32(2, status);
    return wrap_envelope(4, msg);
}

std::vector<uint8_t> encode_position(int32_t tracker_id,
                                     const Vec3& pos,
                                     const Quat& ori,
                                     const Vec3& vel) {
    ProtoWriter msg;
    msg.write_i32(1, tracker_id);
    msg.write_f32(2, pos.x);
    msg.write_f32(3, pos.y);
    msg.write_f32(4, pos.z);
    msg.write_f32(5, ori.x);
    msg.write_f32(6, ori.y);
    msg.write_f32(7, ori.z);
    msg.write_f32(8, ori.w);
    msg.write_i32(9, kSlimeDataSourceFull);
    msg.write_f32(10, vel.x);
    msg.write_f32(11, vel.y);
    msg.write_f32(12, vel.z);
    return wrap_envelope(1, msg);
}

class ProtoReader {
public:
    ProtoReader(const uint8_t* data, size_t len) : data_(data), len_(len) {}

    bool eof() const { return pos_ >= len_; }

    bool read_varint(uint64_t& out) {
        out = 0;
        for (int shift = 0; shift < 64; shift += 7) {
            if (pos_ >= len_) return false;
            uint8_t b = data_[pos_++];
            out |= static_cast<uint64_t>(b & 0x7fu) << shift;
            if ((b & 0x80u) == 0) return true;
        }
        return false;
    }

    bool read_tag(uint32_t& field, uint8_t& wire_type) {
        uint64_t tag = 0;
        if (!read_varint(tag)) return false;
        field = static_cast<uint32_t>(tag >> 3);
        wire_type = static_cast<uint8_t>(tag & 0x7u);
        return true;
    }

    bool read_i32(int32_t& out) {
        uint64_t v = 0;
        if (!read_varint(v)) return false;
        out = static_cast<int32_t>(static_cast<int64_t>(v));
        return true;
    }

    bool read_f32(float& out) {
        if (pos_ + 4 > len_) return false;
        std::memcpy(&out, data_ + pos_, 4);
        pos_ += 4;
        return true;
    }

    bool read_bytes(const uint8_t*& ptr, size_t& out_len) {
        uint64_t n = 0;
        if (!read_varint(n) || n > len_ - pos_) return false;
        ptr = data_ + pos_;
        out_len = static_cast<size_t>(n);
        pos_ += out_len;
        return true;
    }

    bool skip(uint8_t wire_type) {
        switch (wire_type) {
        case 0: {
            uint64_t dummy = 0;
            return read_varint(dummy);
        }
        case 1:
            if (pos_ + 8 > len_) return false;
            pos_ += 8;
            return true;
        case 2: {
            const uint8_t* p = nullptr;
            size_t n = 0;
            return read_bytes(p, n);
        }
        case 5:
            if (pos_ + 4 > len_) return false;
            pos_ += 4;
            return true;
        default:
            return false;
        }
    }

private:
    const uint8_t* data_;
    size_t len_;
    size_t pos_ = 0;
};

struct IncomingTrackerAdded {
    int32_t id = -1;
    int32_t role = 0;
};

struct IncomingTrackerStatus {
    int32_t id = -1;
    int32_t status = kSlimeStatusDisconnected;
};

struct IncomingPosition {
    int32_t id = -1;
    Vec3 pos;
    Quat ori;
    Vec3 vel;
    int32_t data_source = 0;
};

// --- OpenVR host interfaces ---

struct PropValue {
    vr::PropertyTypeTag_t tag = 0;
    vr::ETrackedPropertyError err = vr::TrackedProp_Success;
    std::vector<uint8_t> bytes;
};

class HostProperties final : public vr::IVRProperties {
public:
    void set_prop(vr::PropertyContainerHandle_t handle,
                  vr::ETrackedDeviceProperty prop,
                  vr::PropertyTypeTag_t tag,
                  const void* data,
                  uint32_t size) {
        std::lock_guard<std::mutex> lock(mu_);
        PropValue val;
        val.tag = tag;
        val.err = vr::TrackedProp_Success;
        if (data && size > 0) {
            const auto* p = static_cast<const uint8_t*>(data);
            val.bytes.assign(p, p + size);
        }
        store_[handle][prop] = std::move(val);
    }

    void set_string(vr::PropertyContainerHandle_t handle,
                    vr::ETrackedDeviceProperty prop,
                    const std::string& s) {
        set_prop(handle, prop, vr::k_unStringPropertyTag, s.c_str(), static_cast<uint32_t>(s.size() + 1));
    }

    void set_int32(vr::PropertyContainerHandle_t handle,
                   vr::ETrackedDeviceProperty prop,
                   int32_t v) {
        set_prop(handle, prop, vr::k_unInt32PropertyTag, &v, sizeof(v));
    }

    void set_float(vr::PropertyContainerHandle_t handle,
                   vr::ETrackedDeviceProperty prop,
                   float v) {
        set_prop(handle, prop, vr::k_unFloatPropertyTag, &v, sizeof(v));
    }

    void set_bool(vr::PropertyContainerHandle_t handle,
                  vr::ETrackedDeviceProperty prop,
                  bool v) {
        set_prop(handle, prop, vr::k_unBoolPropertyTag, &v, sizeof(v));
    }

    std::string get_string(vr::PropertyContainerHandle_t handle, vr::ETrackedDeviceProperty prop) {
        std::lock_guard<std::mutex> lock(mu_);
        auto cit = store_.find(handle);
        if (cit == store_.end()) return {};
        auto pit = cit->second.find(prop);
        if (pit == cit->second.end() || pit->second.err != vr::TrackedProp_Success ||
            pit->second.tag != vr::k_unStringPropertyTag || pit->second.bytes.empty()) {
            return {};
        }
        const auto* data = reinterpret_cast<const char*>(pit->second.bytes.data());
        return std::string(data, ::strnlen(data, pit->second.bytes.size()));
    }

    vr::ETrackedPropertyError ReadPropertyBatch(vr::PropertyContainerHandle_t ulContainerHandle,
                                                vr::PropertyRead_t* pBatch,
                                                uint32_t unBatchEntryCount) override {
        if (!pBatch && unBatchEntryCount > 0) {
            return vr::TrackedProp_InvalidOperation;
        }
        if (ulContainerHandle == vr::k_ulInvalidPropertyContainer) {
            for (uint32_t i = 0; i < unBatchEntryCount; ++i) {
                pBatch[i].eError = vr::TrackedProp_InvalidContainer;
            }
            return vr::TrackedProp_InvalidContainer;
        }
        std::lock_guard<std::mutex> lock(mu_);
        auto cit = store_.find(ulContainerHandle);
        for (uint32_t i = 0; i < unBatchEntryCount; ++i) {
            vr::PropertyRead_t& entry = pBatch[i];
            if (cit == store_.end()) {
                entry.unRequiredBufferSize = 0;
                entry.eError = vr::TrackedProp_UnknownProperty;
                if (g_trace) {
                    std::fprintf(stderr, "[trace] ReadPropertyBatch container=%lu prop=%d -> UnknownContainer\n",
                                 static_cast<unsigned long>(ulContainerHandle), static_cast<int>(entry.prop));
                }
                continue;
            }
            auto pit = cit->second.find(entry.prop);
            if (pit == cit->second.end()) {
                entry.unRequiredBufferSize = 0;
                entry.eError = vr::TrackedProp_UnknownProperty;
                if (g_trace && seen_unknown_.insert((ulContainerHandle << 32) | entry.prop).second) {
                    std::fprintf(stderr, "[trace] ReadPropertyBatch container=%lu prop=%d -> UnknownProp\n",
                                 static_cast<unsigned long>(ulContainerHandle), static_cast<int>(entry.prop));
                }
                continue;
            }
            const PropValue& val = pit->second;
            if (val.err != vr::TrackedProp_Success) {
                entry.unRequiredBufferSize = 0;
                entry.eError = val.err;
                continue;
            }
            entry.unTag = val.tag;
            entry.unRequiredBufferSize = static_cast<uint32_t>(val.bytes.size());
            if (!entry.pvBuffer || entry.unBufferSize < entry.unRequiredBufferSize) {
                entry.eError = vr::TrackedProp_BufferTooSmall;
                continue;
            }
            if (!val.bytes.empty()) {
                std::memcpy(entry.pvBuffer, val.bytes.data(), val.bytes.size());
            }
            entry.eError = vr::TrackedProp_Success;
        }
        return vr::TrackedProp_Success;
    }

    vr::ETrackedPropertyError WritePropertyBatch(vr::PropertyContainerHandle_t ulContainerHandle,
                                                 vr::PropertyWrite_t* pBatch,
                                                 uint32_t unBatchEntryCount) override {
        if (!pBatch && unBatchEntryCount > 0) {
            return vr::TrackedProp_InvalidOperation;
        }
        if (ulContainerHandle == vr::k_ulInvalidPropertyContainer) {
            for (uint32_t i = 0; i < unBatchEntryCount; ++i) {
                pBatch[i].eError = vr::TrackedProp_InvalidContainer;
            }
            return vr::TrackedProp_InvalidContainer;
        }
        std::lock_guard<std::mutex> lock(mu_);
        auto& props = store_[ulContainerHandle];
        for (uint32_t i = 0; i < unBatchEntryCount; ++i) {
            vr::PropertyWrite_t& entry = pBatch[i];
            switch (entry.writeType) {
            case vr::PropertyWrite_Set: {
                PropValue val;
                val.tag = entry.unTag;
                val.err = vr::TrackedProp_Success;
                if (entry.pvBuffer && entry.unBufferSize > 0) {
                    const auto* p = static_cast<const uint8_t*>(entry.pvBuffer);
                    val.bytes.assign(p, p + entry.unBufferSize);
                }
                props[entry.prop] = std::move(val);
                entry.eError = vr::TrackedProp_Success;
                break;
            }
            case vr::PropertyWrite_Erase:
                props.erase(entry.prop);
                entry.eError = vr::TrackedProp_Success;
                break;
            case vr::PropertyWrite_SetError: {
                PropValue val;
                val.err = entry.eSetError;
                props[entry.prop] = std::move(val);
                entry.eError = vr::TrackedProp_Success;
                break;
            }
            default:
                entry.eError = vr::TrackedProp_InvalidOperation;
                break;
            }
        }
        return vr::TrackedProp_Success;
    }

    const char* GetPropErrorNameFromEnum(vr::ETrackedPropertyError error) override {
        switch (error) {
        case vr::TrackedProp_Success: return "TrackedProp_Success";
        case vr::TrackedProp_WrongDataType: return "TrackedProp_WrongDataType";
        case vr::TrackedProp_WrongDeviceClass: return "TrackedProp_WrongDeviceClass";
        case vr::TrackedProp_BufferTooSmall: return "TrackedProp_BufferTooSmall";
        case vr::TrackedProp_UnknownProperty: return "TrackedProp_UnknownProperty";
        case vr::TrackedProp_InvalidDevice: return "TrackedProp_InvalidDevice";
        case vr::TrackedProp_CouldNotContactServer: return "TrackedProp_CouldNotContactServer";
        case vr::TrackedProp_ValueNotProvidedByDevice: return "TrackedProp_ValueNotProvidedByDevice";
        case vr::TrackedProp_StringExceedsMaximumLength: return "TrackedProp_StringExceedsMaximumLength";
        case vr::TrackedProp_NotYetAvailable: return "TrackedProp_NotYetAvailable";
        case vr::TrackedProp_PermissionDenied: return "TrackedProp_PermissionDenied";
        case vr::TrackedProp_InvalidOperation: return "TrackedProp_InvalidOperation";
        case vr::TrackedProp_CannotWriteToWildcards: return "TrackedProp_CannotWriteToWildcards";
        case vr::TrackedProp_IPCReadFailure: return "TrackedProp_IPCReadFailure";
        case vr::TrackedProp_OutOfMemory: return "TrackedProp_OutOfMemory";
        case vr::TrackedProp_InvalidContainer: return "TrackedProp_InvalidContainer";
        default: return "TrackedProp_Unknown";
        }
    }

    vr::PropertyContainerHandle_t TrackedDeviceToPropertyContainer(vr::TrackedDeviceIndex_t nDevice) override {
        if (nDevice >= vr::k_unMaxTrackedDeviceCount) {
            return vr::k_ulInvalidPropertyContainer;
        }
        return static_cast<vr::PropertyContainerHandle_t>(nDevice) + 1;
    }

private:
    std::mutex mu_;
    std::unordered_map<vr::PropertyContainerHandle_t, std::unordered_map<vr::ETrackedDeviceProperty, PropValue>> store_;
    std::unordered_set<uint64_t> seen_unknown_;
};

class HostSettings final : public vr::IVRSettings {
public:
    HostSettings() {
        set_bool_internal("driver_standable", "enable", true);
        set_string_internal("trackers", "/devices/standable/Hips", "TrackerRole_Waist");
        set_string_internal("trackers", "/devices/standable/Elbow Left", "TrackerRole_LeftElbow");
        set_string_internal("trackers", "/devices/standable/Elbow Right", "TrackerRole_RightElbow");
        set_string_internal("trackers", "/devices/standable/Knee Left", "TrackerRole_LeftKnee");
        set_string_internal("trackers", "/devices/standable/Knee Right", "TrackerRole_RightKnee");
        set_string_internal("trackers", "/devices/standable/Foot Left", "TrackerRole_LeftFoot");
        set_string_internal("trackers", "/devices/standable/Foot Right", "TrackerRole_RightFoot");
    }

    const char* GetSettingsErrorNameFromEnum(vr::EVRSettingsError eError) override {
        switch (eError) {
        case vr::VRSettingsError_None: return "VRSettingsError_None";
        case vr::VRSettingsError_IPCFailed: return "VRSettingsError_IPCFailed";
        case vr::VRSettingsError_WriteFailed: return "VRSettingsError_WriteFailed";
        case vr::VRSettingsError_ReadFailed: return "VRSettingsError_ReadFailed";
        case vr::VRSettingsError_JsonParseFailed: return "VRSettingsError_JsonParseFailed";
        case vr::VRSettingsError_UnsetSettingHasNoDefault: return "VRSettingsError_UnsetSettingHasNoDefault";
        default: return "VRSettingsError_Unknown";
        }
    }

    void SetBool(const char* sec, const char* key, bool val, vr::EVRSettingsError* err) override {
        std::lock_guard<std::mutex> lock(mu_);
        set_bool_internal(sec ? sec : "", key ? key : "", val);
        if (err) *err = vr::VRSettingsError_None;
    }

    void SetInt32(const char* sec, const char* key, int32_t val, vr::EVRSettingsError* err) override {
        std::lock_guard<std::mutex> lock(mu_);
        ints_[make_key(sec, key)] = val;
        if (err) *err = vr::VRSettingsError_None;
    }

    void SetFloat(const char* sec, const char* key, float val, vr::EVRSettingsError* err) override {
        std::lock_guard<std::mutex> lock(mu_);
        floats_[make_key(sec, key)] = val;
        if (err) *err = vr::VRSettingsError_None;
    }

    void SetString(const char* sec, const char* key, const char* val, vr::EVRSettingsError* err) override {
        std::lock_guard<std::mutex> lock(mu_);
        set_string_internal(sec ? sec : "", key ? key : "", val ? val : "");
        if (err) *err = vr::VRSettingsError_None;
    }

    bool GetBool(const char* sec, const char* key, vr::EVRSettingsError* err) override {
        std::lock_guard<std::mutex> lock(mu_);
        auto it = bools_.find(make_key(sec, key));
        if (it == bools_.end()) {
            if (g_trace) std::fprintf(stderr, "[trace] Settings::GetBool(%s, %s) -> Unset\n", sec ? sec : "", key ? key : "");
            if (err) *err = vr::VRSettingsError_UnsetSettingHasNoDefault;
            return false;
        }
        if (g_trace) std::fprintf(stderr, "[trace] Settings::GetBool(%s, %s) -> %d\n", sec ? sec : "", key ? key : "", it->second);
        if (err) *err = vr::VRSettingsError_None;
        return it->second;
    }

    int32_t GetInt32(const char* sec, const char* key, vr::EVRSettingsError* err) override {
        std::lock_guard<std::mutex> lock(mu_);
        auto it = ints_.find(make_key(sec, key));
        if (it == ints_.end()) {
            if (err) *err = vr::VRSettingsError_UnsetSettingHasNoDefault;
            return 0;
        }
        if (err) *err = vr::VRSettingsError_None;
        return it->second;
    }

    float GetFloat(const char* sec, const char* key, vr::EVRSettingsError* err) override {
        std::lock_guard<std::mutex> lock(mu_);
        auto it = floats_.find(make_key(sec, key));
        if (it == floats_.end()) {
            if (err) *err = vr::VRSettingsError_UnsetSettingHasNoDefault;
            return 0.0f;
        }
        if (err) *err = vr::VRSettingsError_None;
        return it->second;
    }

    void GetString(const char* sec,
                   const char* key,
                   char* val,
                   uint32_t len,
                   vr::EVRSettingsError* err) override {
        std::lock_guard<std::mutex> lock(mu_);
        auto it = strings_.find(make_key(sec, key));
        if (it == strings_.end()) {
            if (val && len > 0) val[0] = '\0';
            if (err) *err = vr::VRSettingsError_UnsetSettingHasNoDefault;
            return;
        }
        if (val && len > 0) {
            std::snprintf(val, len, "%s", it->second.c_str());
        }
        if (err) *err = vr::VRSettingsError_None;
    }

    void RemoveSection(const char* sec, vr::EVRSettingsError* err) override {
        std::lock_guard<std::mutex> lock(mu_);
        std::string prefix = std::string(sec ? sec : "") + "\n";
        erase_prefix(bools_, prefix);
        erase_prefix(ints_, prefix);
        erase_prefix(floats_, prefix);
        erase_prefix(strings_, prefix);
        if (err) *err = vr::VRSettingsError_None;
    }

    void RemoveKeyInSection(const char* sec, const char* key, vr::EVRSettingsError* err) override {
        std::lock_guard<std::mutex> lock(mu_);
        std::string k = make_key(sec, key);
        bools_.erase(k);
        ints_.erase(k);
        floats_.erase(k);
        strings_.erase(k);
        if (err) *err = vr::VRSettingsError_None;
    }

private:
    static std::string make_key(const char* sec, const char* key) {
        return std::string(sec ? sec : "") + "\n" + std::string(key ? key : "");
    }

    void set_bool_internal(const std::string& sec, const std::string& key, bool v) {
        bools_[sec + "\n" + key] = v;
    }

    void set_string_internal(const std::string& sec, const std::string& key, const std::string& v) {
        strings_[sec + "\n" + key] = v;
    }

    template <typename M>
    static void erase_prefix(M& m, const std::string& prefix) {
        for (auto it = m.begin(); it != m.end();) {
            if (it->first.rfind(prefix, 0) == 0) {
                it = m.erase(it);
            } else {
                ++it;
            }
        }
    }

    std::mutex mu_;
    std::unordered_map<std::string, bool> bools_;
    std::unordered_map<std::string, int32_t> ints_;
    std::unordered_map<std::string, float> floats_;
    std::unordered_map<std::string, std::string> strings_;
};

class HostDriverLog final : public vr::IVRDriverLog {
public:
    void Log(const char* pchLogMessage) override {
        if (!pchLogMessage) return;
        std::fprintf(stderr, "[standable-driver] %s", pchLogMessage);
        size_t n = std::strlen(pchLogMessage);
        if (n == 0 || pchLogMessage[n - 1] != '\n') {
            std::fputc('\n', stderr);
        }
    }
};

class HostDriverManager final : public vr::IVRDriverManager {
public:
    uint32_t GetDriverCount() const override { return 1; }

    uint32_t GetDriverName(vr::DriverId_t nDriver, char* pchValue, uint32_t unBufferSize) override {
        if (nDriver != 0) return 0;
        const char* name = "standable";
        uint32_t needed = static_cast<uint32_t>(std::strlen(name) + 1);
        if (pchValue && unBufferSize > 0) {
            std::snprintf(pchValue, unBufferSize, "%s", name);
        }
        return needed;
    }

    vr::DriverHandle_t GetDriverHandle(const char* pchDriverName) override {
        if (pchDriverName && std::strcmp(pchDriverName, "standable") == 0) {
            return kDriverContainerHandle;
        }
        return vr::k_ulInvalidDriverHandle;
    }

    bool IsEnabled(vr::DriverId_t nDriver) const override { return nDriver == 0; }
};

class HostResources final : public vr::IVRResources {
public:
    explicit HostResources(std::string driver_dir) : driver_dir_(std::move(driver_dir)) {}

    uint32_t LoadSharedResource(const char* pchResourceName, char* pchBuffer, uint32_t unBufferLen) override {
        std::string path = resolve_path(pchResourceName ? pchResourceName : "", nullptr);
        if (path.empty()) return 0;
        std::ifstream f(path, std::ios::binary | std::ios::ate);
        if (!f) return 0;
        auto sz = f.tellg();
        if (sz < 0) return 0;
        uint32_t needed = static_cast<uint32_t>(sz);
        if (pchBuffer && unBufferLen >= needed) {
            f.seekg(0);
            f.read(pchBuffer, needed);
        }
        return needed;
    }

    uint32_t GetResourceFullPath(const char* pchResourceName,
                                 const char* pchResourceTypeDirectory,
                                 char* pchPathBuffer,
                                 uint32_t unBufferLen) override {
        std::string path = resolve_path(pchResourceName ? pchResourceName : "", pchResourceTypeDirectory);
        if (path.empty()) return 0;
        uint32_t needed = static_cast<uint32_t>(path.size() + 1);
        if (pchPathBuffer && unBufferLen >= needed) {
            std::memcpy(pchPathBuffer, path.c_str(), needed);
        }
        return needed;
    }

private:
    std::string resolve_path(const std::string& name, const char* type_dir) const {
        if (name.empty()) return {};
        std::string rel = name;
        const std::string tag = "{standable}";
        if (rel.rfind(tag, 0) == 0) {
            rel = rel.substr(tag.size());
        }
        while (!rel.empty() && rel.front() == '/') {
            rel.erase(rel.begin());
        }
        if (type_dir && type_dir[0] != '\0') {
            return driver_dir_ + "/resources/" + type_dir + "/" + rel;
        }
        return driver_dir_ + "/resources/" + rel;
    }

    std::string driver_dir_;
};

struct RegisteredTracker {
    uint32_t openvr_id = 0;
    int32_t wire_id = 0;
    int32_t slime_role = 0;
    std::string serial;
    vr::ITrackedDeviceServerDriver* driver = nullptr;
    bool status_ok = false;
    bool has_pose = false;
    InputPose latest_pose;
};

class HostServerDriver;

class HostContext final : public vr::IVRDriverContext {
public:
    HostContext(HostServerDriver* server,
                HostProperties* props,
                HostSettings* settings,
                HostDriverLog* log,
                HostDriverManager* mgr,
                HostResources* res)
        : server_(server),
          props_(props),
          settings_(settings),
          log_(log),
          mgr_(mgr),
          res_(res) {}

    void* GetGenericInterface(const char* pchInterfaceVersion, vr::EVRInitError* peError) override;

    vr::DriverHandle_t GetDriverHandle() override { return kDriverContainerHandle; }

private:
    HostServerDriver* server_;
    HostProperties* props_;
    HostSettings* settings_;
    HostDriverLog* log_;
    HostDriverManager* mgr_;
    HostResources* res_;
};

class HostServerDriver : public vr::IVRServerDriverHost {
public:
    explicit HostServerDriver(HostProperties* props) : props_(props) {
        props_->set_int32(props_->TrackedDeviceToPropertyContainer(kHmdIndex),
                          vr::Prop_DeviceClass_Int32,
                          vr::TrackedDeviceClass_HMD);
        props_->set_string(props_->TrackedDeviceToPropertyContainer(kHmdIndex),
                           vr::Prop_TrackingSystemName_String,
                           "snailxr");
        props_->set_string(props_->TrackedDeviceToPropertyContainer(kHmdIndex),
                           vr::Prop_ModelNumber_String,
                           "SnailXR HMD");
        props_->set_string(props_->TrackedDeviceToPropertyContainer(kHmdIndex),
                           vr::Prop_SerialNumber_String,
                           "SNAILXR-HMD-001");
        props_->set_string(props_->TrackedDeviceToPropertyContainer(kHmdIndex),
                           vr::Prop_ManufacturerName_String,
                           "SnailXR");
        props_->set_string(props_->TrackedDeviceToPropertyContainer(kHmdIndex),
                           vr::Prop_RenderModelName_String,
                           "generic_hmd");
        props_->set_bool(props_->TrackedDeviceToPropertyContainer(kHmdIndex),
                         vr::Prop_DeviceIsWireless_Bool,
                         true);
        props_->set_float(props_->TrackedDeviceToPropertyContainer(kHmdIndex),
                          vr::Prop_DisplayFrequency_Float,
                          90.0f);

        struct CtrlInit {
            uint32_t idx;
            vr::ETrackedControllerRole role;
            const char* serial;
            const char* model;
        };
        const CtrlInit ctrls[2] = {
            {kLeftCtrlIndex, vr::TrackedControllerRole_LeftHand, "SNAILXR-CTRL-L", "SnailXR Left Controller"},
            {kRightCtrlIndex, vr::TrackedControllerRole_RightHand, "SNAILXR-CTRL-R", "SnailXR Right Controller"},
        };
        for (const auto& c : ctrls) {
            auto cont = props_->TrackedDeviceToPropertyContainer(c.idx);
            props_->set_int32(cont, vr::Prop_DeviceClass_Int32, vr::TrackedDeviceClass_Controller);
            props_->set_int32(cont, vr::Prop_ControllerRoleHint_Int32, c.role);
            props_->set_string(cont, vr::Prop_ControllerType_String, "oculus_touch");
            props_->set_string(cont, vr::Prop_TrackingSystemName_String, "snailxr");
            props_->set_string(cont, vr::Prop_SerialNumber_String, c.serial);
            props_->set_string(cont, vr::Prop_ModelNumber_String, c.model);
            props_->set_string(cont, vr::Prop_ManufacturerName_String, "SnailXR");
            props_->set_string(cont, vr::Prop_RenderModelName_String, "generic_controller");
        }
    }

    void set_incoming_pose(int32_t id, const InputPose& pose, bool has_pos) {
        std::lock_guard<std::mutex> lock(mu_);
        size_t idx = (id == kHmdTrackerId) ? 0 : (id == kLeftCtrlTrackerId) ? 1 : (id == kRightCtrlTrackerId) ? 2 : 99;
        if (idx >= 3) return;
        InputPose& dst = input_poses_[idx];
        dst.connected = pose.connected;
        dst.valid = pose.valid;
        dst.rot = pose.rot;
        if (has_pos) {
            dst.pos = pose.pos;
            dst.vel = pose.vel;
        }
    }

    void set_incoming_status(int32_t id, bool connected) {
        std::lock_guard<std::mutex> lock(mu_);
        size_t idx = (id == kHmdTrackerId) ? 0 : (id == kLeftCtrlTrackerId) ? 1 : (id == kRightCtrlTrackerId) ? 2 : 99;
        if (idx < 3) {
            input_poses_[idx].connected = connected;
            if (!connected) {
                input_poses_[idx].valid = false;
                modified_poses_[idx].connected = false;
                modified_poses_[idx].valid = false;
            }
        }
    }

    std::array<InputPose, 3> snapshot_input_poses() {
        std::lock_guard<std::mutex> lock(mu_);
        return input_poses_;
    }

    std::vector<std::vector<uint8_t>> take_outgoing_packets() {
        std::lock_guard<std::mutex> lock(mu_);
        std::vector<std::vector<uint8_t>> out;
        out.swap(outgoing_);
        return out;
    }

    std::vector<std::vector<uint8_t>> build_replay_packets() {
        std::lock_guard<std::mutex> lock(mu_);
        std::vector<std::vector<uint8_t>> out;
        out.push_back(encode_version(kSlimeProtoVersion));
        if (world_y_sent_) {
            out.push_back(encode_position(
                kHmdTrackerId, {0.0f, world_y_offset_m_, 0.0f}, {0.0f, 0.0f, 0.0f, 1.0f}, {0.0f, 0.0f, 0.0f}));
        }
        for (const auto& kv : trackers_) {
            const RegisteredTracker& t = kv.second;
            if (t.slime_role <= 0) continue;
            out.push_back(encode_tracker_added(t.wire_id, t.serial, t.serial, t.slime_role, "Standable"));
            out.push_back(encode_tracker_status(t.wire_id, t.status_ok ? kSlimeStatusOk : kSlimeStatusDisconnected));
            if (t.has_pose) {
                out.push_back(encode_position(t.wire_id, t.latest_pose.pos, t.latest_pose.rot, t.latest_pose.vel));
            }
        }
        return out;
    }

    bool TrackedDeviceAdded(const char* pchDeviceSerialNumber,
                            vr::ETrackedDeviceClass eDeviceClass,
                            vr::ITrackedDeviceServerDriver* pDriver) override {
        if (!pchDeviceSerialNumber || !pDriver) {
            return false;
        }
        uint32_t idx = 0;
        int32_t wire_id = 0;
        std::string serial = pchDeviceSerialNumber;
        {
            std::lock_guard<std::mutex> lock(mu_);
            if (next_idx_ >= vr::k_unMaxTrackedDeviceCount) {
                return false;
            }
            idx = next_idx_++;
            wire_id = static_cast<int32_t>(idx) + 100;
            auto cont = props_->TrackedDeviceToPropertyContainer(idx);
            props_->set_string(cont, vr::Prop_SerialNumber_String, serial);
            props_->set_int32(cont, vr::Prop_DeviceClass_Int32, eDeviceClass);

            RegisteredTracker rt;
            rt.openvr_id = idx;
            rt.wire_id = wire_id;
            rt.slime_role = map_standable_serial_to_slime_role(serial);
            rt.serial = serial;
            rt.driver = pDriver;
            rt.status_ok = false;
            trackers_[idx] = rt;
        }

        vr::EVRInitError act_err = pDriver->Activate(idx);
        if (act_err != vr::VRInitError_None) {
            std::fprintf(stderr, "snail-standable-host: Activate(%s -> %u) failed: %d\n",
                         serial.c_str(), idx, static_cast<int>(act_err));
            std::lock_guard<std::mutex> lock(mu_);
            trackers_.erase(idx);
            return false;
        }

        // Check controller type fallback in case future Standable changes serial names.
        std::lock_guard<std::mutex> lock(mu_);
        auto it = trackers_.find(idx);
        if (it != trackers_.end()) {
            if (it->second.slime_role <= 0) {
                std::string ctype = props_->get_string(
                    props_->TrackedDeviceToPropertyContainer(idx), vr::Prop_ControllerType_String);
                it->second.slime_role = map_controller_type_to_slime_role(ctype);
            }
            if (it->second.slime_role > 0) {
                outgoing_.push_back(encode_tracker_added(
                    it->second.wire_id, it->second.serial, it->second.serial, it->second.slime_role, "Standable"));
                outgoing_.push_back(encode_tracker_status(it->second.wire_id, kSlimeStatusOk));
                it->second.status_ok = true;
            }
        }
        return true;
    }

    void TrackedDevicePoseUpdated(uint32_t unWhichDevice,
                                  const vr::DriverPose_t& newPose,
                                  uint32_t unPoseStructSize) override {
        if (unPoseStructSize < offsetof(vr::DriverPose_t, deviceIsConnected) + sizeof(bool)) {
            return;
        }

        // Compose world_pos and world_rot using OpenVR's DriverPose_t transforms:
        // world_pos = vecWorldFromDriverTranslation +
        //   rotate(qWorldFromDriverRotation, vecPosition + rotate(qRotation, vecDriverFromHeadTranslation))
        // world_rot = qWorldFromDriverRotation * qRotation * qDriverFromHeadRotation
        std::array<double, 3> head_offset = quat_rotate_vec(newPose.qRotation, newPose.vecDriverFromHeadTranslation);
        double drv_pos[3] = {
            newPose.vecPosition[0] + head_offset[0],
            newPose.vecPosition[1] + head_offset[1],
            newPose.vecPosition[2] + head_offset[2],
        };
        std::array<double, 3> rot_pos = quat_rotate_vec(newPose.qWorldFromDriverRotation, drv_pos);
        Vec3 world_pos{
            static_cast<float>(newPose.vecWorldFromDriverTranslation[0] + rot_pos[0]),
            static_cast<float>(newPose.vecWorldFromDriverTranslation[1] + rot_pos[1]),
            static_cast<float>(newPose.vecWorldFromDriverTranslation[2] + rot_pos[2]),
        };

        vr::HmdQuaternion_t q_w = quat_mul(
            quat_mul(newPose.qWorldFromDriverRotation, newPose.qRotation),
            newPose.qDriverFromHeadRotation);
        Quat world_rot = normalize_quat(q_w.x, q_w.y, q_w.z, q_w.w);

        std::array<double, 3> rot_vel = quat_rotate_vec(newPose.qWorldFromDriverRotation, newPose.vecVelocity);
        Vec3 world_vel{
            std::isfinite(rot_vel[0]) ? static_cast<float>(rot_vel[0]) : 0.0f,
            std::isfinite(rot_vel[1]) ? static_cast<float>(rot_vel[1]) : 0.0f,
            std::isfinite(rot_vel[2]) ? static_cast<float>(rot_vel[2]) : 0.0f,
        };
        if (!std::isfinite(world_pos.x) || !std::isfinite(world_pos.y) || !std::isfinite(world_pos.z)) {
            return;
        }

        bool ok = newPose.deviceIsConnected && newPose.poseIsValid;

        std::lock_guard<std::mutex> lock(mu_);
        if (unWhichDevice < 3) {
            InputPose& mp = modified_poses_[unWhichDevice];
            mp.connected = newPose.deviceIsConnected;
            mp.valid = ok;
            if (ok) {
                mp.pos = world_pos;
                mp.rot = world_rot;
                mp.vel = world_vel;
            }
            has_modified_[unWhichDevice] = true;

            if (unWhichDevice == kHmdIndex && ok && input_poses_[0].valid) {
                float dy = world_pos.y - input_poses_[0].pos.y;
                if (std::isfinite(dy) && std::fabs(dy) <= 10.0f) {
                    if (!world_y_sent_ || std::fabs(dy - world_y_offset_m_) > 1e-4f) {
                        if (outgoing_.size() < 256) {
                            world_y_offset_m_ = dy;
                            world_y_sent_ = true;
                            outgoing_.push_back(encode_position(
                                kHmdTrackerId,
                                {0.0f, dy, 0.0f},
                                {0.0f, 0.0f, 0.0f, 1.0f},
                                {0.0f, 0.0f, 0.0f}));
                        }
                    }
                }
            }
            return;
        }

        auto it = trackers_.find(unWhichDevice);
        if (it == trackers_.end() || it->second.slime_role <= 0) {
            return;
        }
        RegisteredTracker& t = it->second;
        if (ok != t.status_ok) {
            t.status_ok = ok;
            outgoing_.push_back(encode_tracker_status(
                t.wire_id, ok ? kSlimeStatusOk : kSlimeStatusDisconnected));
        }
        if (ok) {
            t.has_pose = true;
            t.latest_pose.connected = true;
            t.latest_pose.valid = true;
            t.latest_pose.pos = world_pos;
            t.latest_pose.rot = world_rot;
            t.latest_pose.vel = world_vel;
            // Avoid unbounded queue growth if snail-server hasn't drained yet.
            if (outgoing_.size() < 256) {
                outgoing_.push_back(encode_position(t.wire_id, world_pos, world_rot, world_vel));
            }
        }
    }

    void VsyncEvent(double /*vsyncTimeOffsetSeconds*/) override {}

    void VendorSpecificEvent(uint32_t /*unWhichDevice*/,
                             vr::EVREventType /*eventType*/,
                             const vr::VREvent_Data_t& /*eventData*/,
                             double /*eventTimeOffset*/) override {}

    bool IsExiting() override { return g_stop.load(std::memory_order_acquire); }

    bool PollNextEvent(vr::VREvent_t* /*pEvent*/, uint32_t /*uncbVREvent*/) override {
        return false;
    }

    void GetRawTrackedDevicePoses(float /*fPredictedSecondsFromNow*/,
                                  vr::TrackedDevicePose_t* pTrackedDevicePoseArray,
                                  uint32_t unTrackedDevicePoseArrayCount) override {
        if (g_trace) {
            static bool once = false;
            if (!once) {
                once = true;
                std::fprintf(stderr, "[trace] GetRawTrackedDevicePoses(count=%u)\n", unTrackedDevicePoseArrayCount);
            }
        }
        if (!pTrackedDevicePoseArray || unTrackedDevicePoseArrayCount == 0) {
            return;
        }
        std::memset(pTrackedDevicePoseArray, 0, sizeof(vr::TrackedDevicePose_t) * unTrackedDevicePoseArrayCount);

        std::lock_guard<std::mutex> lock(mu_);
        for (uint32_t i = 0; i < 3 && i < unTrackedDevicePoseArrayCount; ++i) {
            const InputPose& p = has_modified_[i] ? modified_poses_[i] : input_poses_[i];
            pTrackedDevicePoseArray[i].bDeviceIsConnected = p.connected;
            pTrackedDevicePoseArray[i].bPoseIsValid = p.valid;
            pTrackedDevicePoseArray[i].eTrackingResult = p.valid
                ? vr::TrackingResult_Running_OK
                : vr::TrackingResult_Uninitialized;
            if (p.valid) {
                pose_to_hmd_matrix34(p, pTrackedDevicePoseArray[i].mDeviceToAbsoluteTracking);
                pTrackedDevicePoseArray[i].vVelocity.v[0] = p.vel.x;
                pTrackedDevicePoseArray[i].vVelocity.v[1] = p.vel.y;
                pTrackedDevicePoseArray[i].vVelocity.v[2] = p.vel.z;
            }
        }
        for (const auto& kv : trackers_) {
            if (kv.first >= unTrackedDevicePoseArrayCount) continue;
            const RegisteredTracker& t = kv.second;
            auto& dst = pTrackedDevicePoseArray[kv.first];
            dst.bDeviceIsConnected = t.status_ok;
            dst.bPoseIsValid = t.status_ok && t.has_pose;
            dst.eTrackingResult = dst.bPoseIsValid
                ? vr::TrackingResult_Running_OK
                : vr::TrackingResult_Uninitialized;
            if (dst.bPoseIsValid) {
                pose_to_hmd_matrix34(t.latest_pose, dst.mDeviceToAbsoluteTracking);
                dst.vVelocity.v[0] = t.latest_pose.vel.x;
                dst.vVelocity.v[1] = t.latest_pose.vel.y;
                dst.vVelocity.v[2] = t.latest_pose.vel.z;
            }
        }
    }

    void RequestRestart(const char* /*pchLocalizedReason*/,
                        const char* /*pchExecutableToStart*/,
                        const char* /*pchArguments*/,
                        const char* /*pchWorkingDirectory*/) override {}

    uint32_t GetFrameTimings(vr::Compositor_FrameTiming* /*pTiming*/, uint32_t /*nFrames*/) override {
        return 0;
    }

    void SetDisplayEyeToHead(uint32_t /*unWhichDevice*/,
                             const vr::HmdMatrix34_t& /*eyeToHeadLeft*/,
                             const vr::HmdMatrix34_t& /*eyeToHeadRight*/) override {}

    void SetDisplayProjectionRaw(uint32_t /*unWhichDevice*/,
                                 const vr::HmdRect2_t& /*eyeLeft*/,
                                 const vr::HmdRect2_t& /*eyeRight*/) override {}

    void SetRecommendedRenderTargetSize(uint32_t /*unWhichDevice*/,
                                        uint32_t /*nWidth*/,
                                        uint32_t /*nHeight*/) override {}

private:
    HostProperties* props_;
    std::mutex mu_;
    uint32_t next_idx_ = kFirstDriverDeviceIndex;
    std::array<InputPose, 3> input_poses_{};
    std::array<InputPose, 3> modified_poses_{};
    std::array<bool, 3> has_modified_{false, false, false};
    float world_y_offset_m_ = 0.0f;
    bool world_y_sent_ = false;
    std::map<uint32_t, RegisteredTracker> trackers_;
    std::vector<std::vector<uint8_t>> outgoing_;
};

void* HostContext::GetGenericInterface(const char* pchInterfaceVersion, vr::EVRInitError* peError) {
    if (!pchInterfaceVersion) {
        if (peError) *peError = vr::VRInitError_Init_InvalidInterface;
        return nullptr;
    }
    if (peError) *peError = vr::VRInitError_None;

    if (g_trace) {
        std::fprintf(stderr, "[trace] GetGenericInterface(%s)\n", pchInterfaceVersion);
    }
    if (std::strcmp(pchInterfaceVersion, vr::IVRServerDriverHost_Version) == 0 ||
        std::strcmp(pchInterfaceVersion, "IVRServerDriverHost_005") == 0) {
        return static_cast<vr::IVRServerDriverHost*>(server_);
    }
    if (std::strcmp(pchInterfaceVersion, vr::IVRProperties_Version) == 0) {
        return static_cast<vr::IVRProperties*>(props_);
    }
    if (std::strcmp(pchInterfaceVersion, vr::IVRSettings_Version) == 0) {
        return static_cast<vr::IVRSettings*>(settings_);
    }
    if (std::strcmp(pchInterfaceVersion, vr::IVRDriverLog_Version) == 0) {
        return static_cast<vr::IVRDriverLog*>(log_);
    }
    if (std::strcmp(pchInterfaceVersion, vr::IVRDriverManager_Version) == 0) {
        return static_cast<vr::IVRDriverManager*>(mgr_);
    }
    if (std::strcmp(pchInterfaceVersion, vr::IVRResources_Version) == 0) {
        return static_cast<vr::IVRResources*>(res_);
    }

    if (peError) *peError = vr::VRInitError_Init_InterfaceNotFound;
    return nullptr;
}

bool decode_incoming_frame(const uint8_t* payload, size_t len, HostServerDriver& server) {
    bool updated = false;
    ProtoReader env(payload, len);
    while (!env.eof()) {
        uint32_t field = 0;
        uint8_t wt = 0;
        if (!env.read_tag(field, wt)) return false;
        if (wt != 2) {
            if (!env.skip(wt)) return false;
            continue;
        }
        const uint8_t* sub = nullptr;
        size_t sub_len = 0;
        if (!env.read_bytes(sub, sub_len)) return false;
        ProtoReader r(sub, sub_len);

        if (field == 1) { // Position
            IncomingPosition pos;
            bool has_xyz = false;
            bool ok = true;
            while (!r.eof()) {
                uint32_t f = 0;
                uint8_t w = 0;
                if (!r.read_tag(f, w)) { ok = false; break; }
                switch (f) {
                case 1: ok = (w == 0) && r.read_i32(pos.id); break;
                case 2: ok = (w == 5) && r.read_f32(pos.pos.x); has_xyz = true; break;
                case 3: ok = (w == 5) && r.read_f32(pos.pos.y); has_xyz = true; break;
                case 4: ok = (w == 5) && r.read_f32(pos.pos.z); has_xyz = true; break;
                case 5: ok = (w == 5) && r.read_f32(pos.ori.x); break;
                case 6: ok = (w == 5) && r.read_f32(pos.ori.y); break;
                case 7: ok = (w == 5) && r.read_f32(pos.ori.z); break;
                case 8: ok = (w == 5) && r.read_f32(pos.ori.w); break;
                case 9: ok = (w == 0) && r.read_i32(pos.data_source); break;
                case 10: ok = (w == 5) && r.read_f32(pos.vel.x); break;
                case 11: ok = (w == 5) && r.read_f32(pos.vel.y); break;
                case 12: ok = (w == 5) && r.read_f32(pos.vel.z); break;
                default: ok = r.skip(w); break;
                }
                if (!ok) break;
            }
            if (ok && std::isfinite(pos.ori.x) && std::isfinite(pos.ori.y) &&
                std::isfinite(pos.ori.z) && std::isfinite(pos.ori.w)) {
                bool full_pos = has_xyz && pos.data_source != 1 &&
                                std::isfinite(pos.pos.x) && std::isfinite(pos.pos.y) &&
                                std::isfinite(pos.pos.z);
                InputPose ip;
                ip.connected = true;
                ip.valid = true;
                ip.pos = pos.pos;
                ip.rot = normalize_quat(pos.ori.x, pos.ori.y, pos.ori.z, pos.ori.w);
                ip.vel = {
                    std::isfinite(pos.vel.x) ? pos.vel.x : 0.0f,
                    std::isfinite(pos.vel.y) ? pos.vel.y : 0.0f,
                    std::isfinite(pos.vel.z) ? pos.vel.z : 0.0f,
                };
                server.set_incoming_pose(pos.id, ip, full_pos);
                updated = true;
            }
        } else if (field == 4) { // TrackerStatus
            IncomingTrackerStatus st;
            while (!r.eof()) {
                uint32_t f = 0;
                uint8_t w = 0;
                if (!r.read_tag(f, w)) break;
                switch (f) {
                case 1: r.read_i32(st.id); break;
                case 2: r.read_i32(st.status); break;
                default: r.skip(w); break;
                }
            }
            server.set_incoming_status(st.id, st.status == kSlimeStatusOk);
            updated = true;
        }
    }
    return updated;
}

bool set_nonblocking(int fd) {
    int flags = fcntl(fd, F_GETFL, 0);
    if (flags < 0) return false;
    return fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0;
}

int create_listen_socket(const std::string& path) {
    if (path.empty() || path.size() >= sizeof(sockaddr_un::sun_path)) {
        std::fprintf(stderr, "snail-standable-host: invalid socket path: %s\n", path.c_str());
        return -1;
    }
    ::unlink(path.c_str());
    int fd = ::socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) {
        std::perror("snail-standable-host: socket");
        return -1;
    }
    set_nonblocking(fd);

    sockaddr_un addr{};
    addr.sun_family = AF_UNIX;
    std::snprintf(addr.sun_path, sizeof(addr.sun_path), "%s", path.c_str());
    if (::bind(fd, reinterpret_cast<sockaddr*>(&addr), sizeof(addr)) != 0) {
        std::perror("snail-standable-host: bind");
        ::close(fd);
        return -1;
    }
    ::chmod(path.c_str(), 0600);
    if (::listen(fd, 4) != 0) {
        std::perror("snail-standable-host: listen");
        ::close(fd);
        ::unlink(path.c_str());
        return -1;
    }
    return fd;
}

void print_usage(const char* argv0) {
    std::fprintf(stderr,
                 "Usage: %s --driver-dir <path> --socket <unix_sock> [--hz <fps>] [--oneshot]\n",
                 argv0);
}

} // namespace

int main(int argc, char** argv) {
    if (std::getenv("SNAILXR_STANDABLE_TRACE")) {
        g_trace = true;
    }
    std::signal(SIGPIPE, SIG_IGN);
    std::signal(SIGTERM, handle_signal);
    std::signal(SIGINT, handle_signal);
    prctl(PR_SET_PDEATHSIG, SIGTERM);

    std::string driver_dir;
    std::string socket_path;
    int hz = 120;
    bool oneshot = false;

    if (const char* env_dir = std::getenv("SNAILXR_STANDABLE_DIR")) {
        driver_dir = env_dir;
    }
    if (const char* env_sock = std::getenv("SNAILXR_STANDABLE_SOCKET")) {
        socket_path = env_sock;
    }

    for (int i = 1; i < argc; ++i) {
        std::string arg = argv[i];
        if (arg == "--driver-dir" && i + 1 < argc) {
            driver_dir = argv[++i];
        } else if (arg == "--socket" && i + 1 < argc) {
            socket_path = argv[++i];
        } else if (arg == "--hz" && i + 1 < argc) {
            hz = std::clamp(std::atoi(argv[++i]), 30, 240);
        } else if (arg == "--oneshot") {
            oneshot = true;
        } else if (arg == "--help" || arg == "-h") {
            print_usage(argv[0]);
            return 0;
        } else {
            print_usage(argv[0]);
            return 2;
        }
    }

    if (driver_dir.empty() || socket_path.empty()) {
        print_usage(argv[0]);
        return 2;
    }

    setenv("SteamAppId", "2370570", 0);
    setenv("SteamGameId", "2370570", 0);

    if (::chdir(driver_dir.c_str()) != 0) {
        std::fprintf(stderr, "snail-standable-host: chdir(%s) failed: %s\n",
                     driver_dir.c_str(), std::strerror(errno));
        return 1;
    }

    const std::string bin_dir = driver_dir + "/bin/linux64";
    const std::string steam_so = bin_dir + "/libsteam_api.so";
    const std::string driver_so = bin_dir + "/driver_standable.so";

    void* steam_handle = ::dlopen(steam_so.c_str(), RTLD_NOW | RTLD_GLOBAL);
    if (!steam_handle) {
        std::fprintf(stderr, "snail-standable-host: warning: dlopen(%s) failed: %s\n",
                     steam_so.c_str(), dlerror());
    }

    void* drv_handle = ::dlopen(driver_so.c_str(), RTLD_NOW | RTLD_LOCAL);
    if (!drv_handle) {
        std::fprintf(stderr, "snail-standable-host: dlopen(%s) failed: %s\n",
                     driver_so.c_str(), dlerror());
        return 1;
    }

    using HmdDriverFactoryFn = void* (*)(const char*, int*);
    auto factory = reinterpret_cast<HmdDriverFactoryFn>(::dlsym(drv_handle, "HmdDriverFactory"));
    if (!factory) {
        std::fprintf(stderr, "snail-standable-host: dlsym(HmdDriverFactory) failed: %s\n", dlerror());
        return 1;
    }

    int iface_err = 0;
    auto* provider = static_cast<vr::IServerTrackedDeviceProvider*>(
        factory(vr::IServerTrackedDeviceProvider_Version, &iface_err));
    if (!provider) {
        std::fprintf(stderr, "snail-standable-host: HmdDriverFactory(%s) failed (err=%d)\n",
                     vr::IServerTrackedDeviceProvider_Version, iface_err);
        return 1;
    }

    HostProperties props;
    props.set_string(kDriverContainerHandle, vr::Prop_InstallPath_String, driver_dir);
    HostSettings settings;
    HostDriverLog drv_log;
    HostDriverManager drv_mgr;
    HostResources resources(driver_dir);
    HostServerDriver server(&props);
    HostContext ctx(&server, &props, &settings, &drv_log, &drv_mgr, &resources);

    ensure_chaperone_file();

    std::fprintf(stderr, "snail-standable-host: initializing Standable driver in %s\n", driver_dir.c_str());
    vr::EVRInitError init_err = provider->Init(&ctx);
    if (init_err != vr::VRInitError_None) {
        std::fprintf(stderr, "snail-standable-host: provider->Init failed: %d\n",
                     static_cast<int>(init_err));
        return 1;
    }

    int listen_fd = create_listen_socket(socket_path);
    if (listen_fd < 0) {
        provider->Cleanup();
        return 1;
    }
    std::fprintf(stderr, "snail-standable-host: ready on %s (%d Hz)\n", socket_path.c_str(), hz);

    int client_fd = -1;
    bool had_client = false;
    std::vector<uint8_t> read_buf;
    std::vector<uint8_t> write_buf;
    read_buf.reserve(4096);
    write_buf.reserve(8192);

    const auto frame_period = std::chrono::microseconds(1'000'000 / hz);
    auto next_frame = std::chrono::steady_clock::now();
    std::array<bool, 3> prev_connected{false, false, false};
    auto pump_input_poses = [&]() {
        auto snap = server.snapshot_input_poses();
        for (uint32_t i = 0; i < 3; ++i) {
            if (snap[i].connected || prev_connected[i]) {
                prev_connected[i] = snap[i].connected;
                push_pose_through_vtable(&server, i, make_driver_pose(snap[i]));
            }
        }
    };

    while (!g_stop.load(std::memory_order_acquire)) {
        auto now = std::chrono::steady_clock::now();
        int timeout_ms = 1;
        if (now < next_frame) {
            auto rem_ms = std::chrono::duration_cast<std::chrono::milliseconds>(next_frame - now).count();
            timeout_ms = static_cast<int>(std::clamp<long long>(rem_ms, 1, 10));
        } else {
            timeout_ms = 0;
        }

        pollfd pfds[2]{};
        nfds_t nfds = 0;
        pfds[nfds++] = {listen_fd, POLLIN, 0};
        if (client_fd >= 0) {
            short ev = POLLIN;
            if (!write_buf.empty()) ev |= POLLOUT;
            pfds[nfds++] = {client_fd, ev, 0};
        }

        int pr = ::poll(pfds, nfds, timeout_ms);
        if (pr > 0) {
            if (pfds[0].revents & POLLIN) {
                int cfd = ::accept(listen_fd, nullptr, nullptr);
                if (cfd >= 0) {
                    set_nonblocking(cfd);
                    if (client_fd >= 0) {
                        ::close(client_fd);
                    }
                    client_fd = cfd;
                    had_client = true;
                    read_buf.clear();
                    write_buf.clear();
                    auto replay = server.build_replay_packets();
                    for (const auto& pkt : replay) {
                        write_buf.insert(write_buf.end(), pkt.begin(), pkt.end());
                    }
                }
            }

            if (nfds == 2 && client_fd >= 0 && client_fd == pfds[1].fd) {
                if (pfds[1].revents & (POLLERR | POLLHUP | POLLNVAL)) {
                    ::close(client_fd);
                    client_fd = -1;
                    read_buf.clear();
                    write_buf.clear();
                } else {
                    if (pfds[1].revents & POLLIN) {
                        uint8_t tmp[4096];
                        for (;;) {
                            ssize_t n = ::read(client_fd, tmp, sizeof(tmp));
                            if (n > 0) {
                                if (read_buf.size() + static_cast<size_t>(n) > 65536) {
                                    ::close(client_fd);
                                    client_fd = -1;
                                    read_buf.clear();
                                    write_buf.clear();
                                    break;
                                }
                                read_buf.insert(read_buf.end(), tmp, tmp + n);
                            } else if (n == 0) {
                                ::close(client_fd);
                                client_fd = -1;
                                read_buf.clear();
                                write_buf.clear();
                                break;
                            } else if (errno == EAGAIN || errno == EWOULDBLOCK) {
                                break;
                            } else if (errno == EINTR) {
                                continue;
                            } else {
                                ::close(client_fd);
                                client_fd = -1;
                                read_buf.clear();
                                write_buf.clear();
                                break;
                            }
                        }
                        bool poses_updated = false;
                        size_t read_pos = 0;
                        while (client_fd >= 0 && read_buf.size() - read_pos >= 4) {
                            uint32_t flen = 0;
                            std::memcpy(&flen, read_buf.data() + read_pos, 4);
                            if (flen < 4 || flen > 4096) {
                                ::close(client_fd);
                                client_fd = -1;
                                read_buf.clear();
                                write_buf.clear();
                                read_pos = 0;
                                break;
                            }
                            if (read_buf.size() - read_pos < flen) break;
                            poses_updated |= decode_incoming_frame(read_buf.data() + read_pos + 4, flen - 4, server);
                            read_pos += flen;
                        }
                        if (read_pos > 0) {
                            if (read_pos >= read_buf.size()) {
                                read_buf.clear();
                            } else {
                                read_buf.erase(read_buf.begin(), read_buf.begin() + static_cast<ptrdiff_t>(read_pos));
                            }
                        }
                        if (poses_updated) {
                            pump_input_poses();
                        }
                    }
                }
            }
        }

        now = std::chrono::steady_clock::now();
        if (now >= next_frame) {
            pump_input_poses();
            provider->RunFrame();
            next_frame = now + frame_period;
        }

        if (client_fd >= 0) {
            auto pkts = server.take_outgoing_packets();
            for (const auto& pkt : pkts) {
                if (write_buf.size() + pkt.size() <= 65536) {
                    write_buf.insert(write_buf.end(), pkt.begin(), pkt.end());
                }
            }
            while (!write_buf.empty()) {
                ssize_t w = ::send(client_fd, write_buf.data(), write_buf.size(), MSG_NOSIGNAL);
                if (w > 0) {
                    write_buf.erase(write_buf.begin(), write_buf.begin() + w);
                } else if (w < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
                    break;
                } else if (w < 0 && errno == EINTR) {
                    continue;
                } else {
                    ::close(client_fd);
                    client_fd = -1;
                    read_buf.clear();
                    write_buf.clear();
                    break;
                }
            }
        } else {
            // Drain queue even with no client attached so it doesn't accumulate.
            (void)server.take_outgoing_packets();
            if (oneshot && had_client) {
                break;
            }
        }
    }

    if (client_fd >= 0) {
        ::close(client_fd);
    }
    ::close(listen_fd);
    ::unlink(socket_path.c_str());
    provider->Cleanup();
    return 0;
}
