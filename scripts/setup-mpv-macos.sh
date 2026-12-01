#!/usr/bin/env bash
set -euo pipefail

# Locates or installs libmpv.2.dylib via Homebrew on macOS, copies it and its
# non-system dependencies into apps/desktop/src-tauri/frameworks/, and rewrites
# install names to @loader_path so the .app bundle is portable.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
OUT_DIR="${REPO_ROOT}/apps/desktop/src-tauri/frameworks"
FORCE=0
INCLUDE_YT_DLP=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --out-dir)
      OUT_DIR="$2"
      shift 2
      ;;
    --force)
      FORCE=1
      shift
      ;;
    --include-yt-dlp)
      INCLUDE_YT_DLP=1
      shift
      ;;
    -h|--help)
      cat <<EOF
Usage: $(basename "$0") [--out-dir <dir>] [--include-yt-dlp] [--force]

Options:
  --out-dir <dir>    Destination directory (default: apps/desktop/src-tauri/frameworks)
  --include-yt-dlp   Also install/verify yt-dlp via Homebrew
  --force            Re-copy dylibs even if libmpv.2.dylib already exists
EOF
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "setup-mpv-macos.sh must be run on macOS (Darwin)." >&2
  exit 1
fi

if ! command -v brew >/dev/null 2>&1; then
  echo "Homebrew is required on macOS. Install from https://brew.sh" >&2
  exit 1
fi

if ! brew list --versions mpv >/dev/null 2>&1; then
  echo "Installing mpv via Homebrew..."
  brew install mpv
fi

MPV_PREFIX="$(brew --prefix mpv)"
BREW_PREFIX="$(brew --prefix)"

find_libmpv() {
  local candidates=(
    "${MPV_PREFIX}/lib/libmpv.2.dylib"
    "${BREW_PREFIX}/lib/libmpv.2.dylib"
    "/opt/homebrew/lib/libmpv.2.dylib"
    "/usr/local/lib/libmpv.2.dylib"
  )
  for candidate in "${candidates[@]}"; do
    if [[ -f "${candidate}" ]]; then
      echo "${candidate}"
      return 0
    fi
  done
  return 1
}

SRC_LIBMPV="$(find_libmpv)" || {
  echo "Could not locate libmpv.2.dylib in Homebrew prefixes." >&2
  exit 1
}

mkdir -p "${OUT_DIR}"
DEST_LIBMPV="${OUT_DIR}/libmpv.2.dylib"

if [[ -f "${DEST_LIBMPV}" && "${FORCE}" -eq 0 ]]; then
  echo "libmpv.2.dylib already staged at ${DEST_LIBMPV} (pass --force to refresh)."
else
  echo "Staging ${SRC_LIBMPV} -> ${OUT_DIR}/"
  cp -L "${SRC_LIBMPV}" "${DEST_LIBMPV}"
  chmod 755 "${DEST_LIBMPV}"

  if command -v dylibbundler >/dev/null 2>&1; then
    dylibbundler -of -b -x "${DEST_LIBMPV}" -d "${OUT_DIR}" -p "@loader_path/"
  else
    # Recursively copy non-system Homebrew dylib dependencies and rewrite @loader_path
    is_system_lib() {
      case "$1" in
        /System/*|/usr/lib/*) return 0 ;;
        *) return 1 ;;
      esac
    }

    resolve_dep() {
      local dep="$1"
      local parent_dir="$2"
      if [[ -f "${dep}" ]]; then
        echo "${dep}"
        return 0
      fi
      if [[ "${dep}" == @loader_path/* ]]; then
        local rel="${dep#@loader_path/}"
        [[ -f "${parent_dir}/${rel}" ]] && echo "${parent_dir}/${rel}" && return 0
      fi
      if [[ "${dep}" == @rpath/* ]]; then
        local rel="${dep#@rpath/}"
        for dir in "${MPV_PREFIX}/lib" "${BREW_PREFIX}/lib" "${parent_dir}"; do
          [[ -f "${dir}/${rel}" ]] && echo "${dir}/${rel}" && return 0
        done
      fi
      return 1
    }

    VISITED_LIST=" "
    process_dylib() {
      local target="$1"
      local src_origin="$2"
      local base
      base="$(basename "${target}")"
      case "${VISITED_LIST}" in
        *" ${base} "*) return 0 ;;
      esac
      VISITED_LIST="${VISITED_LIST}${base} "

      install_name_tool -id "@loader_path/${base}" "${target}"

      local deps
      deps="$(otool -L "${target}" | tail -n +2 | awk '{print $1}')"
      local origin_dir
      origin_dir="$(cd "$(dirname "${src_origin}")" && pwd -P)"

      while IFS= read -r dep; do
        [[ -z "${dep}" ]] && continue
        is_system_lib "${dep}" && continue
        local dep_base
        dep_base="$(basename "${dep}")"
        if [[ "${dep_base}" == "${base}" ]]; then
          continue
        fi
        local resolved
        if resolved="$(resolve_dep "${dep}" "${origin_dir}")"; then
          local staged_dep="${OUT_DIR}/${dep_base}"
          if [[ ! -f "${staged_dep}" ]]; then
            cp -L "${resolved}" "${staged_dep}"
            chmod 755 "${staged_dep}"
          fi
          install_name_tool -change "${dep}" "@loader_path/${dep_base}" "${target}"
          process_dylib "${staged_dep}" "${resolved}"
        fi
      done <<< "${deps}"
    }

    REAL_SRC_LIBMPV="$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "${SRC_LIBMPV}" 2>/dev/null || echo "${SRC_LIBMPV}")"
    process_dylib "${DEST_LIBMPV}" "${REAL_SRC_LIBMPV}"
  fi

  # Re-sign modified Mach-O binaries ad-hoc (required on Apple Silicon after install_name_tool)
  for dylib in "${OUT_DIR}"/*.dylib; do
    [[ -f "${dylib}" ]] || continue
    codesign --force --sign - "${dylib}" >/dev/null 2>&1 || true
  done
fi

if [[ "${INCLUDE_YT_DLP}" -eq 1 ]]; then
  if ! command -v yt-dlp >/dev/null 2>&1; then
    echo "Installing yt-dlp via Homebrew..."
    brew install yt-dlp
  fi
fi

echo "macOS libmpv setup complete: ${DEST_LIBMPV}"
