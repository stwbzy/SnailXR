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
# Inestables ya conocidas (dependen de tiempos); se ejecutan aparte con
# reintentos para que sigan contando.
FLAKY_TESTS=(
    dynamic_pcvr_reconfigures_stream_live
    pose_input_ipc::tests::v2_
)

skip=()
for name in "${GPU_TESTS[@]}" "${FLAKY_TESTS[@]}"; do
    skip+=(--skip "$name")
done

echo "== pruebas estables"
cargo test "${WORKSPACE[@]}" --no-fail-fast -- "${skip[@]}"

echo "== pruebas inestables conocidas (hasta 3 intentos)"
cargo test -p snail-server --locked --lib --no-run
for attempt in 1 2 3; do
    if cargo test -p snail-server --locked --lib -- "${FLAKY_TESTS[@]}"; then
        exit 0
    fi
    echo "::warning::pruebas inestables fallidas (intento $attempt de 3)"
done
echo "Las pruebas inestables fallaron 3 veces seguidas: revisarlas como fallo real." >&2
exit 1
