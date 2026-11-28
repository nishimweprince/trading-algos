#!/usr/bin/env bash
# cmb alerts: the apps call it with a message (kill, loss stop, tripwire, feed
# gap, link down, CPU cap); systemd calls it with no argument as ExecStopPost.
# notification-service first (POST /notifications), Telegram directly as the
# fallback, as the repo's other alert hooks do. One alert per message kind per
# 10 min.
#
# Env (from the unit's EnvironmentFile): NOTIFICATION_URL, NOTIFICATION_API_KEY,
# PK_TELEGRAM_BOT_TOKEN, PK_TELEGRAM_ADMIN_USER_IDS, CMB_STATE_DIR.
set -u
msg="${1:-}"
if [[ -z "$msg" ]]; then
  [[ "${SERVICE_RESULT:-success}" == "success" ]] && exit 0
  msg="unit stopped: ${SERVICE_RESULT:-?} exit=${EXIT_CODE:-?}/${EXIT_STATUS:-?}"
fi
host="$(hostname -s)"
text="[cmb ${host}] ${msg}"
state="${CMB_STATE_DIR:-/tmp}/alert.last"
kind="$(printf '%s' "$msg" | cut -d: -f1 | tr -c 'a-zA-Z0-9' '_')"
now="$(date +%s)"
last="$(grep "^${kind} " "$state" 2>/dev/null | cut -d' ' -f2)"
if [[ -n "$last" && $((now - last)) -lt 600 ]]; then exit 0; fi
{ grep -v "^${kind} " "$state" 2>/dev/null; echo "${kind} ${now}"; } > "${state}.tmp" && mv "${state}.tmp" "$state"

if [[ -n "${NOTIFICATION_URL:-}" ]]; then
  body="$(printf '{"message":%s,"channels":["TELEGRAM"],"source":"cmb"}' "$(printf '%s' "$text" | python3 -c 'import json,sys;print(json.dumps(sys.stdin.read()))')")"
  if curl -sS -m 10 -X POST "${NOTIFICATION_URL%/}/notifications" -H 'Content-Type: application/json' \
       ${NOTIFICATION_API_KEY:+-H "Authorization: Bearer ${NOTIFICATION_API_KEY}"} -d "$body" -o /dev/null -w '%{http_code}' | grep -q '^2'; then
    exit 0
  fi
fi
token="${PK_TELEGRAM_BOT_TOKEN:-}"
ids="${PK_TELEGRAM_ADMIN_USER_IDS:-}"
if [[ -z "$token" || -z "$ids" ]]; then
  echo "cmb-alert: no destination for: $text" >&2
  exit 0
fi
IFS=',' read -ra chats <<< "$ids"
for chat in "${chats[@]}"; do
  curl -sS -m 10 "https://api.telegram.org/bot${token}/sendMessage" \
    --data-urlencode "chat_id=${chat}" --data-urlencode "text=${text:0:3900}" -o /dev/null || true
done
