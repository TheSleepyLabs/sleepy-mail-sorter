#!/usr/bin/env bash
# fake-bridge.sh: a fake "Proton Mail Bridge"-like IMAP server (Dovecot in rootless podman)
# for integration-testing the mail sorter. Test-only credentials; never exposed beyond 127.0.0.1.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK="${FAKE_BRIDGE_WORK:-${XDG_RUNTIME_DIR:-/tmp}/sms-fake-bridge}"
NAME="sms-fake-bridge"
# Why a second container? Dovecot treats a connection as "secure" (so allows plaintext LOGIN without TLS) when the
# client address equals its own address. Rootless podman's port forwarding connects from the container's own
# address, which would make "STARTTLS required" a lie. A tiny socat relay on the same private network connects from
# a *different* address, so Dovecot sees an insecure client and refuses LOGIN until STARTTLS, like the real Bridge.
PROXY="sms-fake-bridge-proxy"
NET="sms-fake-bridge-net"
PROXY_IMAGE="docker.io/alpine/socat@sha256:2443f596b9f49110a2c7de7d55cf64f5398caa1943b9552ff11469afab3137ed"
# Verified 2026-12-12: Dovecot 2.4.1 (config syntax is the 2.4 one, NOT 2.3). Digest of the multi-arch index.
IMAGE="docker.io/dovecot/dovecot:2.4.1@sha256:1296e0f1029cdd95e6849fb82f5d142a6e2a46218451773316cea678de75254b"
HOST=127.0.0.1
PORT=11143
USER_NAME="sorter-test@example.com"
USER_PASS="fake-bridge-password-123"
CERT="$WORK/cert.pem"

die() { echo "fake-bridge: $*" >&2; exit 1; }

is_running() {
  [ "$(podman inspect -f '{{.State.Running}}' "$NAME" 2>/dev/null || true)" = "true" ] &&
  [ "$(podman inspect -f '{{.State.Running}}' "$PROXY" 2>/dev/null || true)" = "true" ]
}
exists() { podman container exists "$NAME"; }

make_files() {
  mkdir -p "$WORK"
  if [ ! -s "$CERT" ] || [ ! -s "$WORK/key.pem" ]; then
    openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
      -keyout "$WORK/key.pem" -out "$CERT" \
      -subj "/C=CH/O=Proton AG/CN=127.0.0.1" \
      -addext "subjectAltName=IP:127.0.0.1" >/dev/null 2>&1
  fi
  chmod 644 "$WORK/key.pem" "$CERT"   # test-only key; the container's root must be able to read it
  printf '%s:{PLAIN}%s\n' "$USER_NAME" "$USER_PASS" > "$WORK/users"
  {
cat <<'CONF'
dovecot_config_version = 2.4.1
dovecot_storage_version = 2.4.0
protocols = imap
default_internal_user = vmail
default_internal_group = vmail
default_login_user = vmail
log_path = /dev/stdout
mail_driver = maildir
mail_home = /srv/vmail/%{user}
mail_path = ~/mail
mail_uid = vmail
mail_gid = vmail
# STARTTLS required: no plaintext auth before TLS
ssl = required
auth_allow_cleartext = no
auth_mechanisms = plain login
ssl_server {
  cert_file = /etc/dovecot/fb/cert.pem
  key_file = /etc/dovecot/fb/key.pem
}
namespace inbox {
  inbox = yes
  separator = /
  mailbox_list_layout = fs
CONF
for pair in "Archive:\\Archive" "Sent:\\Sent" "Drafts:\\Drafts" "Trash:\\Trash" "Spam:\\Junk" "All Mail:\\All" "Starred:\\Flagged"; do
  printf '  mailbox "%s" {\n    auto = subscribe\n    special_use = %s\n  }\n' "${pair%%:*}" "${pair#*:}"
done
cat <<'CONF'
}
passdb passwd-file {
  passwd_file_path = /etc/dovecot/fb/users
}
userdb static {
  fields {
    uid = vmail
    gid = vmail
  }
}
service imap-login {
  inet_listener imap {
    port = 1143
  }
  inet_listener imaps {
    port = 0
  }
}
CONF
  } > "$WORK/dovecot.conf"
}

wait_ready() {
  python3 -I - "$HOST" "$PORT" <<'PY'
import imaplib, ssl, sys, time
host, port = sys.argv[1], int(sys.argv[2])
ctx = ssl.create_default_context(); ctx.check_hostname = False; ctx.verify_mode = ssl.CERT_NONE
end = time.time() + 60
while time.time() < end:
    try:
        m = imaplib.IMAP4(host, port, timeout=3)
        m.starttls(ssl_context=ctx); m.logout(); sys.exit(0)
    except Exception:
        time.sleep(0.5)
sys.exit(1)
PY
}

cmd_start() {
  if is_running; then echo "already running"; print_info; return; fi
  cleanup_all
  if ss -ltnH "sport = :$PORT" | grep -q .; then die "port $PORT is already in use"; fi
  make_files
  # Mail storage is a tmpfs inside the container (vanishes on stop; reset = fresh).
  podman network exists "$NET" || podman network create "$NET" >/dev/null
  podman run -d --name "$NAME" --network "$NET" \
    -v "$WORK:/etc/dovecot/fb:ro,Z" \
    -v "$WORK/dovecot.conf:/etc/dovecot/dovecot.conf:ro,Z" \
    --mount type=tmpfs,destination=/srv/vmail,tmpfs-mode=1777 \
    "$IMAGE" >/dev/null
  # the ONLY published port, bound to loopback only
  podman run -d --name "$PROXY" --network "$NET" -p "$HOST:$PORT:1143" \
    "$PROXY_IMAGE" TCP-LISTEN:1143,fork,reuseaddr "TCP:$NAME:1143" >/dev/null
  if ! wait_ready; then
    podman logs "$NAME" 2>&1 | tail -20 >&2 || true
    die "server did not come up within 60 s"
  fi
  print_info
}

print_info() {
  echo "fake bridge up: host=$HOST port=$PORT user=$USER_NAME (STARTTLS required, self-signed cert: $CERT)"
}

cleanup_all() {
  podman rm -f "$PROXY" "$NAME" >/dev/null 2>&1 || true
  podman network rm "$NET" >/dev/null 2>&1 || true
}

cmd_stop() {
  if exists || podman container exists "$PROXY"; then cleanup_all; echo "stopped and removed $NAME, $PROXY and network $NET"; else echo "not running"; fi
}

cmd_status() {
  if is_running; then
    print_info
    podman ps --filter "name=^sms-fake-bridge" --format '{{.Names}}  {{.Image}}  {{.Ports}}  {{.Status}}'
  else
    echo "not running"; return 1
  fi
}

cmd_seed() {
  is_running || die "not running; run: $0 start"
  FAKE_BRIDGE_HOST=$HOST FAKE_BRIDGE_PORT=$PORT FAKE_BRIDGE_USER=$USER_NAME FAKE_BRIDGE_PASSWORD=$USER_PASS \
    python3 -I "$HERE/seed.py" "$HERE/expected.json"
}

cmd_env() {
  cat <<ENV
export FAKE_BRIDGE_HOST=$HOST
export FAKE_BRIDGE_PORT=$PORT
export FAKE_BRIDGE_USER=$USER_NAME
export FAKE_BRIDGE_PASSWORD=$USER_PASS
export FAKE_BRIDGE_CERT=$CERT
ENV
}

case "${1:-}" in
  start) cmd_start ;;
  stop) cmd_stop ;;
  status) cmd_status ;;
  seed) cmd_seed ;;
  reset) cmd_stop; cmd_start; cmd_seed ;;
  env) cmd_env ;;
  *) echo "usage: $0 start|stop|status|seed|reset|env" >&2; exit 2 ;;
esac
