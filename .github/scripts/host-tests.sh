#!/usr/bin/env bash
# Pruebas del host tal y como las ejecuta CI: sin GPU y sin tocar el audio ni
# el escritorio. También sirve en local (desde la raíz del repo): las pruebas de
# GPU se saltan o quedan excluidas aunque el equipo tenga GPU.
#
# openvr-abi-lab queda fuera: su build.rs necesita libopenvr_api y g++, y sus
# pruebas necesitan GPU con VA-API.
set -euo pipefail

# Sin dispositivo Vulkan, las pruebas de GPU detectan que no hay GPU y salen
# antes (con lavapipe algunas intentarían ejecutarse).
export VK_DRIVER_FILES=/nonexistent
export VK_ICD_FILENAMES=/nonexistent
# Ninguna prueba debe hablar con un servidor de audio ni de notificaciones.
export PULSE_SERVER=unix:/nonexistent
export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent

WORKSPACE=(--workspace --exclude openvr-abi-lab --locked)

# Necesitan GPU. Las dos primeras solo miran si existe /dev/dri/renderD128 (o ni
# eso); la tercera además es inestable en equipos con GPU.
GPU_TESTS=(
    zero_copy_check_passes
    frame_host_requires_0700_dir
    host_service_renders_idle_fade_skybox
)

skip=()
for name in "${GPU_TESTS[@]}"; do
    skip+=(--skip "$name")
done

echo "== pruebas del workspace (sin GPU)"
cargo test "${WORKSPACE[@]}" --no-fail-fast -- "${skip[@]}"
