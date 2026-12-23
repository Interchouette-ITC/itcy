# Copyright (c) 2026 Interchouette-ITC
# SPDX-License-Identifier: BUSL-1.1
#
# Headed Brave needs a live X display. Long-running ITCy can keep a stale
# DISPLAY after the desktop session reconnects; pick a socket we own instead.
# shellcheck shell=bash

twitter_brave_x11_dir() {
  echo "${ITCY_X11_UNIX_DIR:-/tmp/.X11-unix}"
}

# Display number from :12, :12.0, unix:12.0, or host:12.0.
twitter_brave_display_num() {
  local display="${1:-}"
  local n="${display##*:}"
  n="${n%%.*}"
  [[ "${n}" =~ ^[0-9]+$ ]] || return 1
  echo "${n}"
}

twitter_brave_display_ok() {
  local display="${1:-}"
  local n sock
  n="$(twitter_brave_display_num "${display}")" || return 1
  sock="$(twitter_brave_x11_dir)/X${n}"
  [[ -S "${sock}" ]] || return 1
  if command -v xdpyinfo >/dev/null 2>&1; then
    DISPLAY="${display}" xdpyinfo >/dev/null 2>&1
    return $?
  fi
  [[ -O "${sock}" ]]
}

twitter_brave_ensure_display() {
  if [[ "${HEADLESS:-${ITCY_TWITTER_HEADLESS:-0}}" == "1" ]]; then
    return 0
  fi
  if [[ -z "${XAUTHORITY:-}" && -n "${HOME:-}" && -f "${HOME}/.Xauthority" ]]; then
    export XAUTHORITY="${HOME}/.Xauthority"
  fi
  if twitter_brave_display_ok "${DISPLAY:-}"; then
    return 0
  fi
  local sock n candidate
  local dir
  dir="$(twitter_brave_x11_dir)"
  for sock in "${dir}"/X*; do
    [[ -S "${sock}" ]] || continue
    [[ -O "${sock}" ]] || continue
    n="${sock##*/X}"
    [[ "${n}" =~ ^[0-9]+$ ]] || continue
    candidate=":${n}"
    if twitter_brave_display_ok "${candidate}"; then
      echo "twitter: DISPLAY=${DISPLAY:-unset} is not usable; using ${candidate}" >&2
      export DISPLAY="${candidate}"
      return 0
    fi
  done
  echo "no live X display for headed Brave (DISPLAY=${DISPLAY:-unset})" >&2
  return 1
}

twitter_brave_cdp_fail() {
  local port="${1:?}"
  local log="${2:?}"
  local detail=""
  if [[ -s "${log}" ]]; then
    detail="$(tail -n 1 "${log}" | tr -d '\r')"
  fi
  if [[ -n "${detail}" ]]; then
    echo "Brave CDP not ready on :${port}: ${detail}" >&2
  else
    echo "Brave CDP not ready on :${port} (see ${log})" >&2
  fi
}
