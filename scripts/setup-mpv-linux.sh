#!/usr/bin/env bash
set -euo pipefail

# Verifies libmpv.so.2 (and optionally yt-dlp) on Linux and stages libmpv.so.2
# into apps/desktop/src-tauri/resources/ when --bundle-appimage is passed.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
OUT_DIR="${REPO_ROOT}/apps/desktop/src-tauri/resources"
BUNDLE_APPIMAGE=0
INCLUDE_YT_DLP=0
FORCE=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --bundle-appimage)
      BUNDLE_APPIMAGE=1
      shift
      ;;
    --out-dir)
      OUT_DIR="$2"
      shift 2
      ;;
    --include-yt-dlp)
      INCLUDE_YT_DLP=1
      shift
      ;;
    --force)
      FORCE=1
      shift
      ;;
    -h|--help)
      cat <<EOF
Usage: $(basename "$0") [--bundle-appimage] [--out-dir <dir>] [--include-yt-dlp] [--force]

Options:
  --bundle-appimage  Stage libmpv.so.2 into resources dir for AppImage bundling
  --out-dir <dir>    Destination directory (default: apps/desktop/src-tauri/resources)
  --include-yt-dlp   Verify yt-dlp is available on PATH
  --force            Overwrite staged libmpv.so.2 if already present
EOF
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "setup-mpv-linux.sh must be run on Linux." >&2
  exit 1
fi

ARCH="$(uname -m)"
SEARCH_DIRS=(
  "/usr/lib/${ARCH}-linux-gnu"
  "/usr/lib/x86_64-linux-gnu"
  "/usr/lib/aarch64-linux-gnu"
  "/usr/lib64"
  "/usr/lib"
  "/lib/${ARCH}-linux-gnu"
  "/lib64"
  "/lib"
)

find_libmpv() {
  for soname in "libmpv.so.2" "libmpv.so.1"; do
    for dir in "${SEARCH_DIRS[@]}"; do
      if [[ -f "${dir}/${soname}" ]]; then
        echo "${dir}/${soname}"
        return 0
      fi
    done
  done

  if command -v ldconfig >/dev/null 2>&1; then
    local cached
    cached="$(ldconfig -p 2>/dev/null | awk '/libmpv\.so\.(2|1)/{print $NF; exit}')"
    if [[ -n "${cached}" && -f "${cached}" ]]; then
      echo "${cached}"
      return 0
    fi
  fi

  return 1
}

SRC_LIBMPV="$(find_libmpv)" || {
  cat >&2 <<EOF
Could not locate libmpv.so.2 on this system.
Install it with your distribution package manager:
  Debian/Ubuntu: sudo apt-get update && sudo apt-get install -y libmpv-dev libmpv2
  Fedora/RHEL:   sudo dnf install -y mpv-libs-devel
  Arch Linux:    sudo pacman -S --noconfirm mpv
EOF
  exit 1
}

echo "Found system libmpv: ${SRC_LIBMPV}"

if [[ "${BUNDLE_APPIMAGE}" -eq 1 ]]; then
  mkdir -p "${OUT_DIR}"
  DEST_LIBMPV="${OUT_DIR}/libmpv.so.2"
  if [[ -f "${DEST_LIBMPV}" && "${FORCE}" -eq 0 ]]; then
    echo "libmpv.so.2 already staged at ${DEST_LIBMPV} (pass --force to overwrite)."
  else
    cp -L "${SRC_LIBMPV}" "${DEST_LIBMPV}"
    chmod 755 "${DEST_LIBMPV}"
    echo "Staged libmpv.so.2 to ${DEST_LIBMPV}"
  fi
fi

if [[ "${INCLUDE_YT_DLP}" -eq 1 ]]; then
  if command -v yt-dlp >/dev/null 2>&1; then
    echo "Found yt-dlp: $(command -v yt-dlp)"
  else
    echo "Warning: yt-dlp not found on PATH. Install via pipx/pip or your package manager." >&2
  fi
fi
