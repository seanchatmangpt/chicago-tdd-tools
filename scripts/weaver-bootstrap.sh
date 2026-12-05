#!/usr/bin/env bash

set -euo pipefail

# run_timeout <duration> <cmd...>: timeout, else gtimeout, else run unguarded.
run_timeout() {
  local dur="$1"; shift
  if command -v timeout >/dev/null 2>&1; then
    timeout "${dur}" "$@"
  elif command -v gtimeout >/dev/null 2>&1; then
    gtimeout "${dur}" "$@"
  else
    "$@"
  fi
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
PROFILE="${PROFILE:-debug}"

# Single source of truth for versions + checksums.
VERSIONS_FILE="${PROJECT_ROOT}/weaver-toolkit/VERSIONS.env"
if [ ! -f "${VERSIONS_FILE}" ]; then
  echo "🚨 ${VERSIONS_FILE} not found" >&2
  exit 2
fi

env_get() {
  sed -n "s/^$1=//p" "${VERSIONS_FILE}" | head -n1
}

WEAVER_VERSION="${WEAVER_VERSION:-$(env_get WEAVER_VERSION)}"
SEMCONV_TAG="${SEMCONV_TAG:-$(env_get SEMCONV_TAG)}"
if [ -z "${WEAVER_VERSION}" ] || [ -z "${SEMCONV_TAG}" ]; then
  echo "🚨 WEAVER_VERSION / SEMCONV_TAG unresolved in ${VERSIONS_FILE}" >&2
  exit 2
fi
REGISTRY_URL="https://github.com/open-telemetry/semantic-conventions.git"
WEAVER_BIN_DIR="${PROJECT_ROOT}/target/${PROFILE}"
WEAVER_BIN_PATH="${WEAVER_BIN_DIR}/weaver"
REGISTRY_DIR="${PROJECT_ROOT}/registry"

TMP_DIRS=()
cleanup() {
  local d
  for d in ${TMP_DIRS[@]+"${TMP_DIRS[@]}"}; do
    rm -rf "${d}"
  done
}
trap cleanup EXIT

log() {
  printf '👉 %s\n' "$1"
}

detect_platform() {
  local arch os download_arch download_os

  arch="$(uname -m)"
  os="$(uname -s)"

  case "${arch}" in
    x86_64|amd64)
      download_arch="x86_64"
      ;;
    arm64|aarch64)
      download_arch="aarch64"
      ;;
    *)
      echo "🚨 Unsupported architecture: ${arch}" >&2
      exit 1
      ;;
  esac

  case "${os}" in
    Linux)
      # musl: static; the gnu asset fails on older glibc (see Dockerfile.weaver).
      download_os="unknown-linux-musl"
      ;;
    Darwin)
      download_os="apple-darwin"
      ;;
    *)
      echo "🚨 Unsupported operating system: ${os}" >&2
      exit 1
      ;;
  esac

  printf '%s-%s' "${download_arch}" "${download_os}"
}

ensure_directory() {
  local dir="$1"
  if [ ! -d "${dir}" ]; then
    log "Creating directory ${dir}"
    mkdir -p "${dir}"
  fi
}

verify_sha256() {
  local file="$1" platform="$2" key expected actual
  key="WEAVER_SHA256_$(printf '%s' "${platform}" | tr '-' '_')"
  expected="${!key:-$(env_get "${key}")}"
  if [ -z "${expected}" ]; then
    echo "⚠️  ${key} empty in ${VERSIONS_FILE}: archive checksum NOT verified" >&2
    return 0
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "${file}" | cut -d' ' -f1)"
  else
    actual="$(shasum -a 256 "${file}" | cut -d' ' -f1)"
  fi
  if [ "${actual}" != "${expected}" ]; then
    echo "🚨 sha256 mismatch for ${platform}: expected ${expected} got ${actual}" >&2
    exit 1
  fi
  log "sha256 verified for ${platform}"
}

download_weaver() {
  if [ -x "${WEAVER_BIN_PATH}" ]; then
    local installed
    installed="$(run_timeout 5s "${WEAVER_BIN_PATH}" --version 2>/dev/null || true)"
    case "${installed}" in
      *" ${WEAVER_VERSION}"|*" ${WEAVER_VERSION} "*)
        log "Weaver ${WEAVER_VERSION} already present at ${WEAVER_BIN_PATH}"
        return
        ;;
      *)
        log "Installed '${installed}' != pinned ${WEAVER_VERSION}; reinstalling"
        ;;
    esac
  fi

  ensure_directory "${WEAVER_BIN_DIR}"

  local platform
  platform="$(detect_platform)"
  local download_url="https://github.com/open-telemetry/weaver/releases/download/v${WEAVER_VERSION}/weaver-${platform}.tar.xz"

  log "Downloading Weaver ${WEAVER_VERSION} for ${platform}"
  local tmp_dir
  tmp_dir="$(mktemp -d)"
  TMP_DIRS+=("${tmp_dir}")

  local archive="${tmp_dir}/weaver.tar.xz"
  if command -v curl >/dev/null 2>&1; then
    run_timeout 60s curl -LsSf "${download_url}" -o "${archive}"
  elif command -v wget >/dev/null 2>&1; then
    run_timeout 60s wget -q "${download_url}" -O "${archive}"
  else
    echo "🚨 Neither curl nor wget is available for download" >&2
    exit 1
  fi

  verify_sha256 "${archive}" "${platform}"

  run_timeout 30s tar -xJf "${archive}" -C "${tmp_dir}"

  local extracted
  extracted="$(find "${tmp_dir}" -type f -name weaver | head -n 1)"
  if [ -z "${extracted}" ]; then
    echo "🚨 Failed to locate weaver binary in archive" >&2
    exit 1
  fi

  mv "${extracted}" "${WEAVER_BIN_PATH}"
  chmod +x "${WEAVER_BIN_PATH}"
  log "Weaver binary installed to ${WEAVER_BIN_PATH}"
}

clone_registry() {
  if [ -d "${REGISTRY_DIR}" ] && [ -d "${REGISTRY_DIR}/.git" ]; then
    log "Registry already present at ${REGISTRY_DIR}"
    return
  fi

  if [ -d "${REGISTRY_DIR}" ]; then
    # registry/ may hold tracked content (e.g. registry/model); never delete it.
    echo "🚨 ${REGISTRY_DIR} exists but is not a git checkout; refusing to remove it." >&2
    echo "   Move it aside manually if a fresh semconv clone is intended." >&2
    exit 2
  fi

  run_timeout 60s git clone --depth 1 --branch "${SEMCONV_TAG}" --single-branch "${REGISTRY_URL}" "${REGISTRY_DIR}"
}

main() {
  download_weaver
  clone_registry

  if [ -x "${WEAVER_BIN_PATH}" ]; then
    run_timeout 5s "${WEAVER_BIN_PATH}" --version || {
      echo "⚠️  Weaver binary installed but version command failed" >&2
      exit 1
    }
  fi

  if [ -d "${REGISTRY_DIR}" ]; then
    log "Semantic convention registry ready at ${REGISTRY_DIR}"
  fi

  log "Weaver bootstrap complete"
}

main "$@"
