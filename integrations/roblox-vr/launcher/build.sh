#!/usr/bin/env bash
set -Eeuo pipefail
umask 077

HERE="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT="$(cd -- "${HERE}/.." && pwd -P)"
SOURCE="${ROOT}/mocktail-vr"
BUILD="${ROOT}/build-roblox-launcher"
DEPS="${ROOT}/build-roblox-launcher-deps"
PIN=eaebb866bc04e79562a1e5416dd6aaa7568f36cb
JOBS="${ROBLOX_VR_BUILD_JOBS:-$(nproc)}"
BUILD_TYPE="${ROBLOX_VR_BUILD_TYPE:-RelWithDebInfo}"

[[ "${JOBS}" =~ ^[1-9][0-9]*$ ]] || { echo 'Invalid build job count' >&2; exit 2; }
if [[ ! -d "${SOURCE}/.git" ]]; then
  git clone --branch vr --single-branch https://github.com/komaruworld/mocktail.git "${SOURCE}"
  git -C "${SOURCE}" checkout --detach "${PIN}"
fi
actual_pin="$(git -C "${SOURCE}" rev-parse HEAD)"
if [[ "${actual_pin}" != "${PIN}" ]]; then
  echo "Unexpected upstream revision (${actual_pin} != ${PIN}); refusing to build" >&2
  exit 2
fi
if [[ -n "$(git -C "${SOURCE}" status --porcelain --untracked-files=normal)" ]]; then
  echo 'Upstream checkout must remain pristine; use the CMake overlay' >&2
  exit 2
fi
git -C "${SOURCE}" submodule update --init --recursive --depth 1

PREFIX_PATH="${ROBLOX_VR_PREFIX_PATH:-}"
if [[ -z "${PREFIX_PATH}" && -d "${ROOT}/../deps/local" ]]; then
  PREFIX_PATH="${ROOT}/../deps/local"
fi
EXTRA_PKG_CONFIG=""

if ! pkg-config --exists libutf8proc 2>/dev/null; then
  mkdir -p -- "${DEPS}/archives" "${DEPS}/root"
  if [[ ! -f "${DEPS}/root/usr/lib/pkgconfig/libutf8proc.pc" ]]; then
    url="$(pacman -Sp libutf8proc | head -n 1)"
    archive="${DEPS}/archives/${url##*/}"
    if [[ ! -f "${archive}" ]]; then
      curl --fail --location --retry 2 --connect-timeout 15 \
        --output "${archive}.part" "${url}"
      mv -- "${archive}.part" "${archive}"
    fi
    tar --extract --file "${archive}" --directory "${DEPS}/root" usr
    find "${DEPS}/root/usr/lib/pkgconfig" -type f -name '*.pc' \
      -exec sed -i \
        -e "s|^prefix=/usr$|prefix=${DEPS}/root/usr|" \
        -e "s|^libdir=/usr/lib$|libdir=${DEPS}/root/usr/lib|" \
        -e "s|^includedir=/usr/include|includedir=${DEPS}/root/usr/include|" {} +
  fi
  while IFS= read -r -d '' link; do
    destination="$(readlink -- "${link}")"
    ln -sfn -- "${DEPS}/root${destination}" "${link}"
  done < <(find "${DEPS}/root/usr" -type l -lname '/usr/*' -print0)
  EXTRA_PKG_CONFIG="${DEPS}/root/usr/lib/pkgconfig"
  PREFIX_PATH="${DEPS}/root/usr;${PREFIX_PATH}"
fi

EXTRA_CMAKE_ARGS=()
if [[ -n "${EXTRA_PKG_CONFIG}" ]]; then
  export PKG_CONFIG_PATH="${EXTRA_PKG_CONFIG}${PKG_CONFIG_PATH:+:${PKG_CONFIG_PATH}}"
  EXTRA_CMAKE_ARGS+=(
    "-DCMAKE_EXE_LINKER_FLAGS=-L${DEPS}/root/usr/lib -Wl,-rpath,${DEPS}/root/usr/lib"
    "-DCMAKE_SHARED_LINKER_FLAGS=-L${DEPS}/root/usr/lib -Wl,-rpath,${DEPS}/root/usr/lib"
  )
fi

cmake -S "${SOURCE}" -B "${BUILD}" -G Ninja \
  -U '*UTF8PROC*' \
  -DCMAKE_BUILD_TYPE="${BUILD_TYPE}" \
  -DCMAKE_PREFIX_PATH="${PREFIX_PATH}" \
  -DPKG_CONFIG_ARGN=--define-prefix \
  -DCMAKE_PROJECT_Mocktail_INCLUDE="${HERE}/overlay.cmake" \
  -DMOCKTAIL_BUILD_FREEBSD_SOCKET_HELPER=OFF \
  -DMOCKTAIL_ENABLE_VR=ON \
  -DBUILD_TESTING=OFF "${EXTRA_CMAKE_ARGS[@]}" "$@"
cmake --build "${BUILD}" --parallel "${JOBS}"
