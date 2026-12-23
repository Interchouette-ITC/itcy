#!/usr/bin/env bash
# X/Twitter production ship via warm Brave profile (pw/profile-x).
#
# Same vault copy + CDP attach as fetch-twitter-pulse.sh. Posts one tweet from a
# UTF-8 text file; optional quote status id as second arg.
#
# Usage:
#   scripts/post-twitter.sh /path/to/tweet.txt
#   scripts/post-twitter.sh /path/to/tweet.txt 1234567890
# Prints JSON {ok,status_id,url,reply_url,detail} to stdout.
# Optional ITCY_TWITTER_REPLY_TEXT_FILE: post that text as a reply to the new tweet.
# Optional ITCY_TWITTER_IN_REPLY_TO_STATUS_ID: post the text file as a reply under that parent.
set -euo pipefail
TEXT_FILE="${1:?tweet text file required}"
QUOTE_ID="${2:-}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
if [[ ! -f "$TEXT_FILE" ]]; then
  echo "tweet text file missing: $TEXT_FILE" >&2
  exit 2
fi

unset PLAYWRIGHT_BROWSERS_PATH

export NVM_DIR="${NVM_DIR:-$HOME/.nvm}"
if [[ -s "${NVM_DIR}/nvm.sh" ]]; then
  # shellcheck source=/dev/null
  . "${NVM_DIR}/nvm.sh"
  nvm use default >/dev/null 2>&1 || true
fi

NPX="$(command -v npx || true)"
if [[ -z "${NPX}" ]]; then
  echo "npx not found; enable nvm or put Node on PATH" >&2
  exit 1
fi

BROWSER_BIN="${ITCY_BROWSER_EXECUTABLE:-}"
if [[ -z "$BROWSER_BIN" ]]; then
  for candidate in /usr/bin/brave-browser /usr/bin/brave-browser-stable /usr/bin/chromium /usr/bin/chromium-browser; do
    if [[ -x "$candidate" ]]; then
      BROWSER_BIN="$candidate"
      break
    fi
  done
fi
if [[ -z "$BROWSER_BIN" || ! -x "$BROWSER_BIN" ]]; then
  echo "no system browser (brave/chromium); set ITCY_BROWSER_EXECUTABLE=" >&2
  exit 1
fi

GOLD="${ITCY_TWITTER_PROFILE_DIR:-${ROOT}/pw/profile-x}"
COOKIES="${GOLD}/Default/Cookies"
if [[ ! -d "${GOLD}" ]]; then
  echo "twitter gold profile missing: ${GOLD} (log in headed Brave once)" >&2
  exit 1
fi
if [[ ! -f "${COOKIES}" ]]; then
  echo "twitter gold Cookies missing: ${COOKIES}" >&2
  exit 1
fi
if [[ -e "${GOLD}/SingletonLock" ]]; then
  echo "twitter gold profile locked (close Brave using ${GOLD}; do not kill -9)" >&2
  exit 1
fi

# Refuse before any browser launch if the vault looks logged out.
if ! python3 - "${COOKIES}" <<'PY'
import sqlite3, shutil, sys, tempfile
from pathlib import Path

src = Path(sys.argv[1])
td = tempfile.mkdtemp()
try:
    shutil.copy2(src, Path(td) / "Cookies")
    for side in ("Cookies-journal", "Cookies-wal"):
        p = src.parent / side
        if p.is_file():
            shutil.copy2(p, Path(td) / side)
    con = sqlite3.connect(f"file:{td}/Cookies?mode=ro", uri=True)
    names = {
        r[0]
        for r in con.execute(
            "select name from cookies where host_key like '%x.com%' or host_key like '%twitter%'"
        )
    }
finally:
    shutil.rmtree(td, ignore_errors=True)
need = {"auth_token", "ct0"}
missing = sorted(need - names)
if missing:
    print(
        "twitter session cold (missing cookies: "
        + ", ".join(missing)
        + "). Log in headed once on gold pw/profile-x, then close Brave with the window X.",
        file=sys.stderr,
    )
    raise SystemExit(2)
PY
then
  exit 2
fi

RUN_ROOT="${ITCY_TWITTER_RUN_DIR:-${ROOT}/pw/profile-x-run}"
# shellcheck source=lib/twitter-brave-lock.sh
. "${ROOT}/scripts/lib/twitter-brave-lock.sh"
# shellcheck source=lib/twitter-brave-display.sh
. "${ROOT}/scripts/lib/twitter-brave-display.sh"
twitter_brave_acquire_lock "${RUN_ROOT}" || exit 1
WORK="${RUN_ROOT}/run-$$"
BRAVE_PID=""
CDP_PORT=""
BRAVE_LOG="/tmp/itcy-twitter-brave-$$.log"

cleanup() {
  if [[ -n "${BRAVE_PID}" ]] && kill -0 "${BRAVE_PID}" 2>/dev/null; then
    kill -TERM "${BRAVE_PID}" 2>/dev/null || true
  fi
  pkill -TERM -f "user-data-dir=${WORK}" 2>/dev/null || true
  for _ in $(seq 1 20); do
    if ! pgrep -f "user-data-dir=${WORK}" >/dev/null 2>&1; then
      break
    fi
    sleep 0.25
  done
  rm -rf "${WORK}" 2>/dev/null || true
  sleep 0.5
  rm -rf "${WORK}" 2>/dev/null || true
}
trap cleanup EXIT

mkdir -p "${WORK}"
if command -v rsync >/dev/null 2>&1; then
  rsync -a \
    --delete \
    --exclude=SingletonLock \
    --exclude=SingletonCookie \
    --exclude=SingletonSocket \
    --exclude='Singleton*' \
    "${GOLD}/" "${WORK}/"
else
  cp -a "${GOLD}/." "${WORK}/"
  rm -f "${WORK}/SingletonLock" "${WORK}/SingletonCookie" "${WORK}/SingletonSocket" \
    "${WORK}"/Singleton* 2>/dev/null || true
fi

# Drop restored tabs from the gold copy so CDP starts with a single blank page.
rm -rf "${WORK}/Default/Sessions" \
  "${WORK}/Default/Session Storage" \
  "${WORK}/Default/Sessions" 2>/dev/null || true
rm -f \
  "${WORK}/Default/Current Session" \
  "${WORK}/Default/Last Session" \
  "${WORK}/Default/Current Tabs" \
  "${WORK}/Default/Last Tabs" \
  "${WORK}/Default/"*"Session" \
  "${WORK}/Default/"*"Tabs" 2>/dev/null || true

export npm_config_loglevel=error
"${NPX}" -y -p playwright true >/dev/null 2>&1 || true
PW_JSON="$(ls -dt "${HOME}/.npm/_npx/"*/node_modules/playwright/package.json 2>/dev/null | head -1 || true)"
if [[ -z "${PW_JSON}" || ! -f "${PW_JSON}" ]]; then
  echo "playwright package not found under ~/.npm/_npx (npx -y -p playwright failed)" >&2
  exit 1
fi

# Headed by default (X is hostile to headless). Override with ITCY_TWITTER_HEADLESS=1.
HEADLESS="${ITCY_TWITTER_HEADLESS:-0}"
BRAVE_ARGS_BASE=(
  --user-data-dir="${WORK}"
  --no-first-run
  --no-default-browser-check
  --disable-session-crashed-bubble
  --disable-blink-features=AutomationControlled
  --no-startup-window
)
if [[ "${HEADLESS}" == "1" ]]; then
  BRAVE_ARGS_BASE+=(--headless=new)
fi
twitter_brave_ensure_display || exit 1

PREFERRED_PORT="${ITCY_TWITTER_CDP_PORT:-}"
PORT_CANDIDATES=()
if [[ -n "${PREFERRED_PORT}" ]]; then
  PORT_CANDIDATES+=("${PREFERRED_PORT}")
fi
for p in $(seq 9230 9299); do
  PORT_CANDIDATES+=("${p}")
done

ready=0
LAST_PORT=""
for try_port in "${PORT_CANDIDATES[@]}"; do
  LAST_PORT="${try_port}"
  if ! twitter_brave_port_free "${try_port}"; then
    continue
  fi
  : >"${BRAVE_LOG}"
  nohup "${BROWSER_BIN}" \
    "${BRAVE_ARGS_BASE[@]}" \
    --remote-debugging-port="${try_port}" \
    >"${BRAVE_LOG}" 2>&1 9>&- &
  BRAVE_PID=$!
  for _ in $(seq 1 50); do
    if ! kill -0 "${BRAVE_PID}" 2>/dev/null; then
      break
    fi
    if twitter_brave_cdp_ready "${try_port}"; then
      ready=1
      CDP_PORT="${try_port}"
      break
    fi
    sleep 0.2
  done
  if [[ "${ready}" == "1" ]]; then
    break
  fi
  if [[ -n "${BRAVE_PID}" ]] && kill -0 "${BRAVE_PID}" 2>/dev/null; then
    kill -TERM "${BRAVE_PID}" 2>/dev/null || true
  fi
  BRAVE_PID=""
  pkill -TERM -f "user-data-dir=${WORK}" 2>/dev/null || true
  sleep 0.3
done

if [[ "${ready}" != "1" ]]; then
  twitter_brave_cdp_fail "${CDP_PORT:-${LAST_PORT:-9230}}" "${BRAVE_LOG}"
  exit 1
fi

cd "${ROOT}"
# Hard ceiling: a hung CDP session must not leave Brave open forever.
set +e
timeout --signal=TERM --kill-after=20s 360s \
  env PLAYWRIGHT_REQUIRE_FROM="${PW_JSON}" ITCY_TWITTER_CDP_URL="http://127.0.0.1:${CDP_PORT}" \
  ITCY_TWITTER_POST_TEXT_FILE="${TEXT_FILE}" ITCY_TWITTER_QUOTE_STATUS_ID="${QUOTE_ID}" \
  ITCY_TWITTER_REPLY_TEXT_FILE="${ITCY_TWITTER_REPLY_TEXT_FILE:-}" \
  ITCY_TWITTER_IN_REPLY_TO_STATUS_ID="${ITCY_TWITTER_IN_REPLY_TO_STATUS_ID:-}" \
  ITCY_X_SHIP_DEBUG_DIR="${ITCY_X_SHIP_DEBUG_DIR:-${ROOT}/pw/screenshots/x-ship}" \
  node "${ROOT}/scripts/post-twitter.mjs"
rc=$?
set -e
if [[ "${rc}" -eq 124 ]]; then
  echo '{"ok":false,"detail":"Brave X post timed out (360s); browser cleaned up by shell"}' 
  exit 1
fi
exit "${rc}"
