#!/usr/bin/env bash
set -euxo pipefail -o posix
SESSION_NAME="${SESSION_NAME:?session is not set and SESSION_NAME is not available}"
DEVO_SESSION_KEY="$(printf '%s' "$SESSION_NAME" | od -A n -t x1 -v | tr -d '[:space:]')"
if [ -z "$DEVO_SESSION_KEY" ]; then
  echo "devo: the session name is empty" >&2
  exit 1
fi
DEVO_EXISTING_SESSION_ID="$(tmux list-sessions -F '#{session_id}	#{@devo_session_key}	#{session_name}' 2>/dev/null | DEVO_SESSION_NAME="$SESSION_NAME" awk -F '\t' -v key="$DEVO_SESSION_KEY" '$2 "" == key "" || $3 "" == ENVIRON["DEVO_SESSION_NAME"] "" { print $1; exit }' || true)"
if [ -n "$DEVO_EXISTING_SESSION_ID" ]; then
  echo "devo: tmux session already exists: $SESSION_NAME" >&2
  exit 1
fi
if [ "${#DEVO_SESSION_KEY}" -gt 255 ]; then
  echo "devo: the session name is longer than 127 bytes, the limit for its directory name: $SESSION_NAME" >&2
  exit 1
fi
DEVO_RUNTIME_DIR="${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}/devo"
DEVO_SESSION_DIR="$DEVO_RUNTIME_DIR/$DEVO_SESSION_KEY"
if [ -L "$DEVO_SESSION_DIR" ]; then
  echo "refusing to use symbolic link: $DEVO_SESSION_DIR" >&2
  exit 1
fi
if [ -e "$DEVO_SESSION_DIR" ] && [ ! -O "$DEVO_SESSION_DIR" ]; then
  echo "refusing to use directory owned by another user: $DEVO_SESSION_DIR" >&2
  exit 1
fi
rm -rf "$DEVO_SESSION_DIR"
DEVO_SESSION_ID="$(tmux new-session -d -s "$SESSION_NAME" -P -F '#{session_id}')"
tmux set-option -t "$DEVO_SESSION_ID" @devo_session_key "$DEVO_SESSION_KEY"
if [ -L "$DEVO_RUNTIME_DIR" ]; then
  echo "refusing to use symbolic link: $DEVO_RUNTIME_DIR" >&2
  exit 1
fi
if [ -e "$DEVO_RUNTIME_DIR" ] && [ ! -O "$DEVO_RUNTIME_DIR" ]; then
  echo "refusing to use directory owned by another user: $DEVO_RUNTIME_DIR" >&2
  exit 1
fi
mkdir -p "$DEVO_RUNTIME_DIR"
chmod 700 "$DEVO_RUNTIME_DIR"
if [ -L "$DEVO_SESSION_DIR" ]; then
  echo "refusing to use symbolic link: $DEVO_SESSION_DIR" >&2
  exit 1
fi
if [ -e "$DEVO_SESSION_DIR" ] && [ ! -O "$DEVO_SESSION_DIR" ]; then
  echo "refusing to use directory owned by another user: $DEVO_SESSION_DIR" >&2
  exit 1
fi
mkdir -p "$DEVO_SESSION_DIR"
chmod 700 "$DEVO_SESSION_DIR"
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
  set -x
} 2>/dev/null
# tmux set-hook -t <session> session-closed may not fire due to tmux issue #4267
# https://github.com/tmux/tmux/issues/4267
# Workaround: use a global session-closed hook and filter by #{hook_session_name}.
DEVO_HOOK_INDEX=$(( $(printf '%s' "$SESSION_NAME" | cksum | cut -d' ' -f1) % 2147483647 ))
DEVO_SESSION_CLEANUP_SCRIPT="$DEVO_SESSION_DIR/cleanup.sh"
cat > "$DEVO_SESSION_CLEANUP_SCRIPT" <<__DEVO_HOOK__
#!/usr/bin/env bash
set -euo pipefail -o posix
hook_session_name="\$1"
target_session_name="\$2"
if [ "\$hook_session_name" != "\$target_session_name" ]; then
  exit 0
fi
export SESSION_NAME="\$target_session_name"
echo end
tmux set-hook -gu "session-closed[$DEVO_HOOK_INDEX]" || true
rm -rf "$DEVO_SESSION_DIR"
__DEVO_HOOK__
chmod +x "$DEVO_SESSION_CLEANUP_SCRIPT"
tmux set-hook -g "session-closed[$DEVO_HOOK_INDEX]" "run-shell '$DEVO_SESSION_CLEANUP_SCRIPT #{hook_session_name} $SESSION_NAME'"
ROOT_PANE="$(tmux list-panes -t "$DEVO_SESSION_ID" -F '#{pane_id}' | head -n1)"
PANE_BACKEND="$ROOT_PANE"
tmux select-pane -t "${PANE_BACKEND}" -T 'backend'
tmux set-option -p -t "${PANE_BACKEND}" @devo_task_id 'backend'
tmux send-keys -t "${PANE_BACKEND}" "source \"$DEVO_ENV_SNAPSHOT\"" Enter
tmux send-keys -t "${PANE_BACKEND}" '$DEV_CMD make start-backend-dev' Enter
PANE_REPL="$(tmux split-window -t "${PANE_BACKEND}" -h -P -F '#{pane_id}')"
tmux select-pane -t "${PANE_REPL}" -T 'repl'
tmux set-option -p -t "${PANE_REPL}" @devo_task_id 'repl'
tmux send-keys -t "${PANE_REPL}" "source \"$DEVO_ENV_SNAPSHOT\"" Enter
tmux send-keys -t "${PANE_REPL}" '$DEV_CMD make -C backend repl NREPL_HOST='"'"'${BIND_IP}'"'"'' Enter
tmux send-keys -t "${PANE_REPL}" '(go)' Enter
PANE_FRONTEND="$(tmux split-window -t "${PANE_BACKEND}" -v -P -F '#{pane_id}')"
tmux select-pane -t "${PANE_FRONTEND}" -T 'frontend'
tmux set-option -p -t "${PANE_FRONTEND}" @devo_task_id 'frontend'
tmux send-keys -t "${PANE_FRONTEND}" "source \"$DEVO_ENV_SNAPSHOT\"" Enter
tmux send-keys -t "${PANE_FRONTEND}" '$DEV_CMD $DEV_FRONTEND' Enter
PANE_KINTONE_JS="$(tmux split-window -t "${PANE_FRONTEND}" -v -P -F '#{pane_id}')"
tmux select-pane -t "${PANE_KINTONE_JS}" -T 'kintone_js'
tmux set-option -p -t "${PANE_KINTONE_JS}" @devo_task_id 'kintone_js'
tmux send-keys -t "${PANE_KINTONE_JS}" "source \"$DEVO_ENV_SNAPSHOT\"" Enter
tmux send-keys -t "${PANE_KINTONE_JS}" '$DEV_CMD $DEV_KINTONE_JS' Enter
PANE_COMPOSE="$(tmux split-window -t "${PANE_REPL}" -v -P -F '#{pane_id}')"
tmux select-pane -t "${PANE_COMPOSE}" -T 'compose'
tmux set-option -p -t "${PANE_COMPOSE}" @devo_task_id 'compose'
tmux send-keys -t "${PANE_COMPOSE}" "source \"$DEVO_ENV_SNAPSHOT\"" Enter
tmux send-keys -t "${PANE_COMPOSE}" 'env UID=$(id -u) GID=$(id -g) HOST_IP='"'"'${BIND_IP}'"'"' docker compose -p $COMPOSE_PROJECT_NAME up' Enter
# hook_session_started runs once after panes and task commands are started.
export SESSION_NAME
echo started "$SESSION_NAME"

