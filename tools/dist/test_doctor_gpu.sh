#!/usr/bin/env bash
# Synthetic multi-GPU, NVIDIA modeset, and vendor-override tests for tools/dist/snailxr-doctor.
# Uses mocked vulkaninfo/vainfo/sysfs/dev nodes in a throwaway directory.
set -uo pipefail

DIST=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
T=$(mktemp -d "${TMPDIR:-/tmp}/snailxr-gpu-doctor-test.XXXXXX")
cleanup() { rm -rf "$T"; }
trap cleanup EXIT

PASSED=0
FAILED=0
SCENARIO=""
scenario() {
    SCENARIO=$1
    echo "== $1"
}
check() {
    local desc=$1
    shift
    if "$@" >/dev/null 2>&1; then
        PASSED=$((PASSED + 1))
    else
        FAILED=$((FAILED + 1))
        echo "  FAIL [$SCENARIO] $desc"
    fi
}
check_not() {
    local desc=$1
    shift
    if "$@" >/dev/null 2>&1; then
        FAILED=$((FAILED + 1))
        echo "  FAIL [$SCENARIO] $desc"
    else
        PASSED=$((PASSED + 1))
    fi
}

FAKES=$T/fakes
mkdir -p "$FAKES"
fake() {
    printf '#!/usr/bin/env bash\n' >"$FAKES/$1"
    cat >>"$FAKES/$1"
    chmod 755 "$FAKES/$1"
}

fake systemctl <<'EOF'
exit 1
EOF
fake getconf <<'EOF'
echo "glibc 2.99"
EOF
fake ldd <<'EOF'
exit 0
EOF
fake pactl <<'EOF'
exit 0
EOF
fake ss <<'EOF'
exit 0
EOF
fake getcap <<'EOF'
exit 0
EOF
fake vainfo <<'EOF'
printf '      VAProfileHEVCMain               :\tVAEntrypointEncSliceLP\n'
EOF
fake vulkaninfo <<'EOF'
printf '%s\n' "${FAKE_VULKANINFO:-}"
EOF
fake ldconfig <<'EOF'
printf '%s\n' "${FAKE_LDCONFIG:-}"
EOF

new_hybrid_box() {
    BOX=$T/$1
    H=$BOX/home
    ROOT=$BOX/root
    mkdir -p "$H/.local/share/snailxr/current/bin" \
        "$H/.local/share/snailxr/current/openvr/bin/linux64" \
        "$ROOT/etc" "$ROOT/dev/dri" "$ROOT/sys/class/drm/renderD128/device" \
        "$ROOT/sys/class/drm/renderD129/device" \
        "$ROOT/sys/dev/char/226:128" "$ROOT/sys/dev/char/226:129" \
        "$ROOT/sys/module/nvidia_drm/parameters" \
        "$BOX/tmp" "$BOX/run"
    : >"$ROOT/dev/dri/renderD128"
    : >"$ROOT/dev/dri/renderD129"
    printf '0x8086\n' >"$ROOT/sys/class/drm/renderD128/device/vendor"
    printf 'PCI_SLOT_NAME=0000:00:02.0\n' >"$ROOT/sys/class/drm/renderD128/device/uevent"
    printf 'DEVNAME=dri/renderD128\n' >"$ROOT/sys/dev/char/226:128/uevent"
    printf '0x10de\n' >"$ROOT/sys/class/drm/renderD129/device/vendor"
    printf 'PCI_SLOT_NAME=0000:01:00.0\n' >"$ROOT/sys/class/drm/renderD129/device/uevent"
    printf 'DEVNAME=dri/renderD129\n' >"$ROOT/sys/dev/char/226:129/uevent"
    printf '#!/bin/sh\nexit 0\n' >"$H/.local/share/snailxr/current/bin/snail-server"
    chmod 755 "$H/.local/share/snailxr/current/bin/snail-server"
    : >"$H/.local/share/snailxr/current/openvr/bin/linux64/vrclient.so"
    printf 'nvenc=yes\n' >"$H/.local/share/snailxr/current/release-info"
    EXTRA=()
}

HYBRID_VK="GPU0:
VkPhysicalDeviceProperties:
	vendorID       = 0x10005
	deviceType     = PHYSICAL_DEVICE_TYPE_CPU
	deviceName     = llvmpipe (LLVM 19.1, 256 bits)
GPU1:
VkPhysicalDeviceProperties:
	vendorID       = 0x8086
	deviceType     = PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU
	deviceName     = Intel(R) Graphics (ADL)
VkPhysicalDeviceDrmPropertiesEXT:
	hasRender      = true
	renderMajor    = 226
	renderMinor    = 128
VkPhysicalDevicePCIBusInfoPropertiesEXT:
	pciDomain      = 0
	pciBus         = 0
	pciDevice      = 2
	pciFunction    = 0
GPU2:
VkPhysicalDeviceProperties:
	vendorID       = 0x10de
	deviceType     = PHYSICAL_DEVICE_TYPE_DISCRETE_GPU
	deviceName     = NVIDIA GeForce RTX 4070 Laptop GPU
VkPhysicalDeviceDrmPropertiesEXT:
	hasRender      = true
	renderMajor    = 226
	renderMinor    = 129
VkPhysicalDevicePCIBusInfoPropertiesEXT:
	pciDomain      = 0
	pciBus         = 1
	pciDevice      = 0
	pciFunction    = 0"

run_doctor() {
    env -i HOME="$H" PATH="$FAKES:/usr/bin:/bin" TMPDIR="$BOX/tmp" LANG=C.UTF-8 \
        XDG_RUNTIME_DIR="$BOX/run" \
        SNAILXR_CAPTURE_PREFIX="$ROOT/libexec/snailxr" \
        SNAILXR_SYSCONF_DIR="$ROOT/etc" \
        SNAILXR_DEV_DIR="$ROOT/dev" \
        SNAILXR_SYS_DIR="$ROOT/sys" \
        SNAILXR_RESERVED_PORTS_FILE="$ROOT/reserved_ports" \
        FAKE_VULKANINFO="$HYBRID_VK" \
        FAKE_LDCONFIG="	libnvidia-encode.so.1 (libc6,x86-64) => /usr/lib/libnvidia-encode.so.1" \
        "${EXTRA[@]}" "$DIST/snailxr-doctor" >"$BOX/out" 2>&1
}

scenario "hybrid laptop prefers discrete NVIDIA dGPU over Intel iGPU and flags modeset=N"
new_hybrid_box hybrid_nvidia_modeset_off
printf 'N\n' >"$ROOT/sys/module/nvidia_drm/parameters/modeset"
run_doctor
check "selects discrete renderD129 over iGPU renderD128" grep -qF "auto-discovered render node for Vulkan GPU: $ROOT/dev/dri/renderD129 (NVIDIA)" "$BOX/out"
check "fails when nvidia-drm.modeset=0" grep -qF "[FAIL] nvidia-drm.modeset=0" "$BOX/out"
check "recommends nvidia-drm.modeset=1" grep -qF "nvidia-drm.modeset=1" "$BOX/out"

scenario "hybrid laptop passes modeset check when nvidia-drm.modeset=Y"
new_hybrid_box hybrid_nvidia_modeset_on
printf 'Y\n' >"$ROOT/sys/module/nvidia_drm/parameters/modeset"
run_doctor
check "reports modeset enabled" grep -qF "[ OK ] nvidia-drm.modeset=1 is enabled" "$BOX/out"
check_not "no modeset failure" grep -qF "nvidia-drm.modeset=0" "$BOX/out"

scenario "SNAILXR_GPU_VENDOR=0x8086 overrides selection to Intel iGPU"
new_hybrid_box vendor_override
printf 'Y\n' >"$ROOT/sys/module/nvidia_drm/parameters/modeset"
EXTRA=(SNAILXR_GPU_VENDOR=0x8086)
run_doctor
check "picks Intel renderD128 on vendor override" grep -qF "auto-discovered render node for Vulkan GPU: $ROOT/dev/dri/renderD128 (Intel)" "$BOX/out"

scenario "SNAILXR_GPU_INDEX=0 picks first hardware GPU (skipping llvmpipe)"
new_hybrid_box index_override
printf 'Y\n' >"$ROOT/sys/module/nvidia_drm/parameters/modeset"
EXTRA=(SNAILXR_GPU_INDEX=0)
run_doctor
check "picks Intel renderD128 for hardware index 0" grep -qF "auto-discovered render node for Vulkan GPU: $ROOT/dev/dri/renderD128 (Intel)" "$BOX/out"

echo
echo "test_doctor_gpu: $PASSED passed, $FAILED failed"
[ "$FAILED" -eq 0 ]
