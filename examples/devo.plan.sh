#!/usr/bin/env bash
set -euxo pipefail -o posix
SESSION_NAME="${SESSION_NAME:?session is not set and SESSION_NAME is not available}"
if [[ $SESSION_NAME =~ [[:cntrl:]] ]]; then
  echo 'devo: the session name must not contain control characters' >&2
  exit 1
fi
DEVO_SESSION_KEY="$(printf '%s' "$SESSION_NAME" | od -A n -t x1 -v | tr -d '[:space:]')"
if [ -z "$DEVO_SESSION_KEY" ]; then
  echo "devo: the session name is empty" >&2
  exit 1
fi
DEVO_TMUX_SESSIONS="$(tmux -u list-sessions -F '#{session_id}	#{@devo_session_key}	#{session_name}' 2>/dev/null || true)"
DEVO_EXISTING_SESSION_ID="$(printf '%s\n' "$DEVO_TMUX_SESSIONS" | DEVO_SESSION_NAME="$SESSION_NAME" awk -F '\t' -v key="$DEVO_SESSION_KEY" '$2 "" == key "" { id = $1; exit } $2 == "" && $3 "" == ENVIRON["DEVO_SESSION_NAME"] "" && named == "" { named = $1 } END { if (id != "") print id; else if (named != "") print named }')"
if [ -n "$DEVO_EXISTING_SESSION_ID" ]; then
  echo "devo: tmux session already exists: $SESSION_NAME" >&2
  exit 1
fi
if [ "${#DEVO_SESSION_KEY}" -gt 255 ]; then
  echo "devo: the session name is longer than 127 bytes, the limit for its directory name: $SESSION_NAME" >&2
  exit 1
fi
if [ -n "${XDG_RUNTIME_DIR:-}" ]; then
  DEVO_RUNTIME_DIR="$XDG_RUNTIME_DIR/devo"
else
  DEVO_RUNTIME_DIR="${TMPDIR:-/tmp}/devo-$(id -u)"
fi
if [ ! -e "$DEVO_RUNTIME_DIR" ] && [ ! -L "$DEVO_RUNTIME_DIR" ]; then
  mkdir -p -m 700 "$DEVO_RUNTIME_DIR"
fi
if [ -L "$DEVO_RUNTIME_DIR" ] || [ ! -d "$DEVO_RUNTIME_DIR" ] || [ ! -O "$DEVO_RUNTIME_DIR" ]; then
  echo "devo: refusing to use $DEVO_RUNTIME_DIR: not a directory owned by the current user, or a symbolic link" >&2
  exit 1
fi
chmod 700 "$DEVO_RUNTIME_DIR"
DEVO_SESSION_DIR="$DEVO_RUNTIME_DIR/$DEVO_SESSION_KEY"
if [ -L "$DEVO_SESSION_DIR" ] || { [ -e "$DEVO_SESSION_DIR" ] && [ ! -O "$DEVO_SESSION_DIR" ]; }; then
  echo "devo: refusing to use $DEVO_SESSION_DIR: a symbolic link, or not owned by the current user" >&2
  exit 1
fi
# tmux normalizes dots and colons in session names to underscores.
# Use a tmux-assigned name when that display name is already in use.
# new-session expands its name as a format, so each # is doubled.
DEVO_TMUX_NAME="$(printf '%s' "$SESSION_NAME" | tr '.:' '__')"
if printf '%s\n' "$DEVO_TMUX_SESSIONS" | DEVO_TMUX_NAME="$DEVO_TMUX_NAME" awk -F '\t' '$3 "" == ENVIRON["DEVO_TMUX_NAME"] "" { found = 1 } END { exit !found }'; then
  DEVO_SESSION_ID="$(tmux new-session -d -P -F '#{session_id}')"
else
  DEVO_SESSION_ID="$(tmux new-session -d -s "${SESSION_NAME//\#/##}" -P -F '#{session_id}')"
fi
# Until the panes are ready, a failure removes the new session.
trap 'tmux kill-session -t "$DEVO_SESSION_ID" || true' EXIT
tmux set-option -t "$DEVO_SESSION_ID" @devo_session_key "$DEVO_SESSION_KEY"
rm -rf -- "$DEVO_SESSION_DIR"
mkdir -m 700 "$DEVO_SESSION_DIR"
trap 'rm -rf -- "$DEVO_SESSION_DIR"; tmux kill-session -t "$DEVO_SESSION_ID" || true' EXIT
{
  set +x
  DEVO_ENV_SNAPSHOT="$DEVO_SESSION_DIR/env.sh"
  : > "$DEVO_ENV_SNAPSHOT"
  chmod 600 "$DEVO_ENV_SNAPSHOT"
  printf 'export %s=%q\n' 'DEV_CMD' "${DEV_CMD-}" >> "$DEVO_ENV_SNAPSHOT"
  printf 'export %s=%q\n' 'DEV_FRONTEND' "${DEV_FRONTEND-}" >> "$DEVO_ENV_SNAPSHOT"
  printf 'export %s=%q\n' 'DEV_KINTONE_JS' "${DEV_KINTONE_JS-}" >> "$DEVO_ENV_SNAPSHOT"
  printf 'export %s=%q\n' 'BIND_IP' "${BIND_IP-}" >> "$DEVO_ENV_SNAPSHOT"
  printf 'export %s=%q\n' 'COMPOSE_PROJECT_NAME' "${COMPOSE_PROJECT_NAME-}" >> "$DEVO_ENV_SNAPSHOT"
  printf -v DEVO_ENV_SOURCE 'source %q' "$DEVO_ENV_SNAPSHOT"
  set -x
} 2>/dev/null
# tmux set-hook -t <session> session-closed may not fire due to tmux issue #4267
# https://github.com/tmux/tmux/issues/4267
# Workaround: use a global session-closed hook and filter by #{hook_session}.
DEVO_HOOK_INDEX=$(( $(printf '%s' "$SESSION_NAME" | cksum | cut -d' ' -f1) % 2147483647 ))
DEVO_SESSION_CLEANUP_SCRIPT="$DEVO_SESSION_DIR/cleanup.sh"
{
  printf '#!/usr/bin/env bash\n'
  printf 'devo_session_id=%q\n' "$DEVO_SESSION_ID"
  printf 'devo_session_dir=%q\n' "$DEVO_SESSION_DIR"
  printf 'devo_session_name=%q\n' "$SESSION_NAME"
  printf 'devo_hook_index=%q\n' "$DEVO_HOOK_INDEX"
} > "$DEVO_SESSION_CLEANUP_SCRIPT"
cat >> "$DEVO_SESSION_CLEANUP_SCRIPT" <<'__DEVO_HOOK__'
if [ "${1-}" != "$devo_session_id" ]; then
  exit 0
fi
trap 'tmux set-hook -gu "session-closed[$devo_hook_index]" || true; rm -rf -- "$devo_session_dir"' EXIT
export SESSION_NAME="$devo_session_name"
(
set -euo pipefail -o posix
echo end
)
__DEVO_HOOK__
chmod +x "$DEVO_SESSION_CLEANUP_SCRIPT"
DEVO_HOOK_COMMAND="'$(printf '%s' "$DEVO_SESSION_CLEANUP_SCRIPT" | sed -e "s/'/'\\\\''/g" -e 's/#/##/g')' '#{hook_session}'"
DEVO_HOOK_COMMAND="run-shell '$(printf '%s' "$DEVO_HOOK_COMMAND" | sed "s/'/'\\\\''/g")'"
tmux set-hook -g "session-closed[$DEVO_HOOK_INDEX]" "$DEVO_HOOK_COMMAND"
trap 'tmux kill-session -t "$DEVO_SESSION_ID" || true' EXIT
ROOT_PANE="$(tmux list-panes -t "$DEVO_SESSION_ID" -F '#{pane_id}' | head -n1)"
PANE_BACKEND="$ROOT_PANE"
tmux set-option -p -t "${PANE_BACKEND}" @devo_task_id 'backend'
tmux select-pane -t "${PANE_BACKEND}" -T '#{@devo_task_id}'
tmux send-keys -t "${PANE_BACKEND}" -l -- "$DEVO_ENV_SOURCE"
tmux send-keys -t "${PANE_BACKEND}" Enter
tmux send-keys -t "${PANE_BACKEND}" -l -- '$DEV_CMD make start-backend-dev'
tmux send-keys -t "${PANE_BACKEND}" Enter
PANE_REPL="$(tmux split-window -t "${PANE_BACKEND}" -h -P -F '#{pane_id}')"
tmux set-option -p -t "${PANE_REPL}" @devo_task_id 'repl'
tmux select-pane -t "${PANE_REPL}" -T '#{@devo_task_id}'
tmux send-keys -t "${PANE_REPL}" -l -- "$DEVO_ENV_SOURCE"
tmux send-keys -t "${PANE_REPL}" Enter
tmux send-keys -t "${PANE_REPL}" -l -- '$DEV_CMD make -C backend repl NREPL_HOST='"'"'${BIND_IP}'"'"''
tmux send-keys -t "${PANE_REPL}" Enter
tmux send-keys -t "${PANE_REPL}" -l -- '(go)'
tmux send-keys -t "${PANE_REPL}" Enter
PANE_FRONTEND="$(tmux split-window -t "${PANE_BACKEND}" -v -P -F '#{pane_id}')"
tmux set-option -p -t "${PANE_FRONTEND}" @devo_task_id 'frontend'
tmux select-pane -t "${PANE_FRONTEND}" -T '#{@devo_task_id}'
tmux send-keys -t "${PANE_FRONTEND}" -l -- "$DEVO_ENV_SOURCE"
tmux send-keys -t "${PANE_FRONTEND}" Enter
tmux send-keys -t "${PANE_FRONTEND}" -l -- '$DEV_CMD $DEV_FRONTEND'
tmux send-keys -t "${PANE_FRONTEND}" Enter
PANE_KINTONE_JS="$(tmux split-window -t "${PANE_FRONTEND}" -v -P -F '#{pane_id}')"
tmux set-option -p -t "${PANE_KINTONE_JS}" @devo_task_id 'kintone_js'
tmux select-pane -t "${PANE_KINTONE_JS}" -T '#{@devo_task_id}'
tmux send-keys -t "${PANE_KINTONE_JS}" -l -- "$DEVO_ENV_SOURCE"
tmux send-keys -t "${PANE_KINTONE_JS}" Enter
tmux send-keys -t "${PANE_KINTONE_JS}" -l -- '$DEV_CMD $DEV_KINTONE_JS'
tmux send-keys -t "${PANE_KINTONE_JS}" Enter
PANE_COMPOSE="$(tmux split-window -t "${PANE_REPL}" -v -P -F '#{pane_id}')"
tmux set-option -p -t "${PANE_COMPOSE}" @devo_task_id 'compose'
tmux select-pane -t "${PANE_COMPOSE}" -T '#{@devo_task_id}'
tmux send-keys -t "${PANE_COMPOSE}" -l -- "$DEVO_ENV_SOURCE"
tmux send-keys -t "${PANE_COMPOSE}" Enter
tmux send-keys -t "${PANE_COMPOSE}" -l -- 'env UID=$(id -u) GID=$(id -g) HOST_IP='"'"'${BIND_IP}'"'"' docker compose -p $COMPOSE_PROJECT_NAME up'
tmux send-keys -t "${PANE_COMPOSE}" Enter
trap - EXIT
# hook_session_started runs once after panes and task commands are started.
export SESSION_NAME
echo started "$SESSION_NAME"

