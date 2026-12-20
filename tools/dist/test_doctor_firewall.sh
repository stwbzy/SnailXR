#!/usr/bin/env bash
# Focused tests for firewalld and UFW detection in tools/dist/snailxr-doctor.
# Uses mocked binaries in a throwaway PATH and redirected system directories.
set -uo pipefail

DIST=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
T=$(mktemp -d "${TMPDIR:-/tmp}/snailxr-fw-test.XXXXXX")
cleanup() { rm -rf "$T"; }
trap cleanup EXIT

PASSED=0
FAILED=0
SCENARIO=""
scenario() {
    SCENARIO=$1
    echo "== $1"
}
check() {
    local desc=$1
    shift
    if "$@" >/dev/null 2>&1; then
        PASSED=$((PASSED + 1))
    else
        FAILED=$((FAILED + 1))
        echo "  FAIL [$SCENARIO] $desc"
    fi
}
check_not() {
    local desc=$1
    shift
    if "$@" >/dev/null 2>&1; then
        FAILED=$((FAILED + 1))
        echo "  FAIL [$SCENARIO] $desc"
    else
        PASSED=$((PASSED + 1))
    fi
}

FAKES=$T/fakes
mkdir -p "$FAKES"
fake() {
    printf '#!/usr/bin/env bash\n' >"$FAKES/$1"
    cat >>"$FAKES/$1"
    chmod 755 "$FAKES/$1"
}

fake systemctl <<'EOF'
exit 1
EOF
fake getconf <<'EOF'
echo "glibc 2.99"
EOF
fake ldd <<'EOF'
exit 0
EOF
fake pactl <<'EOF'
exit 0
EOF
fake vainfo <<'EOF'
printf '      VAProfileHEVCMain               :\tVAEntrypointEncSliceLP\n'
EOF
fake ss <<'EOF'
exit 0
EOF
fake getcap <<'EOF'
exit 0
EOF
fake ip <<'EOF'
case "$*" in
    "-o route show default")
        [ -n "${FAKE_IP_DEFAULT:-}" ] && printf '%s\n' "$FAKE_IP_DEFAULT"
        exit 0
        ;;
    "-4 route")
        [ -n "${FAKE_IP_ROUTE4:-}" ] && printf '%s\n' "$FAKE_IP_ROUTE4"
        exit 0
        ;;
esac
exit 1
EOF
fake firewall-cmd <<'EOF'
case "$*" in
    "--state")
        [ "${FAKE_FWD_ACTIVE:-0}" = 1 ] && { echo running; exit 0; }
        exit 252
        ;;
    "--get-active-zones")
        [ -n "${FAKE_FWD_ZONES:-}" ] && { printf '%s\n' "$FAKE_FWD_ZONES"; exit 0; }
        exit 1
        ;;
    "--get-default-zone")
        [ -n "${FAKE_FWD_DEFAULT:-}" ] && { printf '%s\n' "$FAKE_FWD_DEFAULT"; exit 0; }
        exit 1
        ;;
    "--list-all"*)
        if [ -n "${FAKE_FWD_EXPECT_ARGS:-}" ] && [ "$*" != "$FAKE_FWD_EXPECT_ARGS" ]; then
            echo "unexpected args: $*" >&2
            exit 99
        fi
        [ "${FAKE_FWD_DENY:-0}" = 1 ] && exit 1
        printf '%s\n' "${FAKE_FWD_LIST_ALL:-}"
        exit 0
        ;;
esac
exit 1
EOF
fake ufw <<'EOF'
if [ "${1:-}" = "status" ] && [ -n "${FAKE_UFW_STATUS:-}" ]; then
    printf '%s\n' "$FAKE_UFW_STATUS"
    exit 0
fi
exit 1
EOF

new_box() {
    BOX=$T/$1
    H=$BOX/home
    ROOT=$BOX/root
    mkdir -p "$H/.local/share/snailxr/current/bin" "$H/.local/share/snailxr/current/openvr/bin/linux64" \
        "$ROOT/etc" "$ROOT/dev/dri" "$BOX/tmp" "$BOX/run"
    : >"$ROOT/dev/dri/renderD128"
    printf '#!/bin/sh\nexit 0\n' >"$H/.local/share/snailxr/current/bin/snail-server"
    chmod 755 "$H/.local/share/snailxr/current/bin/snail-server"
    : >"$H/.local/share/snailxr/current/openvr/bin/linux64/vrclient.so"
    EXTRA=()
}

run_doctor() {
    env -i HOME="$H" PATH="$FAKES:/usr/bin:/bin" TMPDIR="$BOX/tmp" LANG=C.UTF-8 \
        XDG_RUNTIME_DIR="$BOX/run" \
        SNAILXR_CAPTURE_PREFIX="$ROOT/libexec/snailxr" \
        SNAILXR_SYSCONF_DIR="$ROOT/etc" \
        SNAILXR_DEV_DIR="$ROOT/dev" \
        SNAILXR_RESERVED_PORTS_FILE="$ROOT/reserved_ports" \
        "${EXTRA[@]}" "$DIST/snailxr-doctor" >"$BOX/out" 2>&1
}

DEFAULT_IP="default via 192.168.1.1 dev wlp4s0 proto dhcp metric 600
default via 192.168.1.1 dev enp5s0 proto dhcp metric 100"
ROUTE4="default via 192.168.1.1 dev enp5s0 proto dhcp src 192.168.1.20 metric 100
192.168.1.0/24 dev enp5s0 proto kernel scope link src 192.168.1.20 metric 100"
ZONES="docker
  interfaces: docker0
FedoraWorkstation (default)
  interfaces: enp5s0 wlp4s0"

scenario "firewalld active zone FedoraWorkstation with LAN-scoped rich rules"
new_box fwd_rich_ok
EXTRA=(
    FAKE_FWD_ACTIVE=1
    FAKE_IP_DEFAULT="$DEFAULT_IP"
    FAKE_IP_ROUTE4="$ROUTE4"
    FAKE_FWD_ZONES="$ZONES"
    FAKE_FWD_EXPECT_ARGS="--list-all --zone=FedoraWorkstation"
    FAKE_FWD_LIST_ALL="FedoraWorkstation (active)
  interfaces: enp5s0
  ports:
  rich rules:
	rule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39450\" protocol=\"udp\" accept
	rule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39451\" protocol=\"tcp\" accept limit value=\"30/s\"
	rule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39452\" protocol=\"udp\" accept"
)
run_doctor
check "reports OK for FedoraWorkstation rich rules" grep -qF "[ OK ] firewalld allows the three ports in zone 'FedoraWorkstation'" "$BOX/out"
check_not "no firewalld warning" grep -q '\[WARN\] firewalld' "$BOX/out"

scenario "firewalld rejects drop/reject/mark/comments/wrong-proto/substring/source-port"
new_box fwd_rich_traps
EXTRA=(
    FAKE_FWD_ACTIVE=1
    FAKE_IP_DEFAULT="$DEFAULT_IP"
    FAKE_IP_ROUTE4="$ROUTE4"
    FAKE_FWD_ZONES="$ZONES"
    FAKE_FWD_EXPECT_ARGS="--list-all --zone=FedoraWorkstation"
    FAKE_FWD_LIST_ALL="FedoraWorkstation (active)
  ports: 39450/tcp 394510/tcp 139452/udp
  forward-ports: port=39450:proto=udp:toport=39450
  source-ports: 39451/tcp 39452/udp
  rich rules:
	# rule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39450\" protocol=\"udp\" accept
	rule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39450\" protocol=\"udp\" reject
	rule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39451\" protocol=\"tcp\" drop
	rule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39452\" protocol=\"udp\" mark set=\"1\"
	rule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39450\" protocol=\"tcp\" accept
	rule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"394500\" protocol=\"udp\" accept
	rule family=\"ipv4\" source address=\"192.168.1.0/24\" source-port port=\"39451\" protocol=\"tcp\" accept
	rule family=\"ipv4\" source address=\"192.168.1.0/24\" forward-port port=\"39452\" protocol=\"udp\" to-port=\"9999\" accept
	rule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39450\" protocol=\"udp\" log prefix=\"accept\" reject
	rule family=\"ipv6\" port port=\"39450\" protocol=\"udp\" accept
	rule family=\"ipv6\" port port=\"39451\" protocol=\"tcp\" accept
	rule family=\"ipv6\" port port=\"39452\" protocol=\"udp\" accept"
)
run_doctor
check "warns all three ports missing" grep -qF "[WARN] firewalld is running and zone 'FedoraWorkstation' does not allow: 39450/udp 39451/tcp 39452/udp" "$BOX/out"
check "recommends zone-scoped LAN rich rule" grep -qF "sudo firewall-cmd --permanent --zone=FedoraWorkstation --add-rich-rule='rule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39450\" protocol=\"udp\" accept'" "$BOX/out"
check "recommends reload" grep -qF "sudo firewall-cmd --reload" "$BOX/out"
check_not "never recommends global --add-port" grep -qF -- "--add-port=" "$BOX/out"

scenario "firewalld plain ports (exact and range) and default-zone fallback"
new_box fwd_ports_ok
EXTRA=(
    FAKE_FWD_ACTIVE=1
    FAKE_IP_DEFAULT="default via 10.0.0.1 dev unmatched0"
    FAKE_FWD_ZONES="$ZONES"
    FAKE_FWD_DEFAULT="home"
    FAKE_FWD_EXPECT_ARGS="--list-all --zone=home"
    FAKE_FWD_LIST_ALL="home (active)
  ports: 39450-39452/udp 39451/tcp
  rich rules:"
)
run_doctor
check "reports OK for plain ports in fallback zone home" grep -qF "[ OK ] firewalld allows the three ports in zone 'home'" "$BOX/out"

scenario "firewalld unreadable rules warn with active zone"
new_box fwd_denied
EXTRA=(
    FAKE_FWD_ACTIVE=1
    FAKE_IP_DEFAULT="$DEFAULT_IP"
    FAKE_FWD_ZONES="$ZONES"
    FAKE_FWD_EXPECT_ARGS="--list-all --zone=FedoraWorkstation"
    FAKE_FWD_DENY=1
)
run_doctor
check "warns cannot read" grep -qF "firewalld is running; its rules cannot be read without privileges" "$BOX/out"
check "suggests list-all with zone" grep -qF "sudo firewall-cmd --list-all --zone=FedoraWorkstation" "$BOX/out"

scenario "firewalld without LAN CIDR avoids global --add-port"
new_box fwd_no_lan
EXTRA=(
    FAKE_FWD_ACTIVE=1
    FAKE_FWD_DEFAULT="public"
    FAKE_FWD_EXPECT_ARGS="--list-all --zone=public"
    FAKE_FWD_LIST_ALL="public
  ports:
  rich rules:"
)
run_doctor
check "warns missing ports" grep -qF "[WARN] firewalld is running and zone 'public' does not allow: 39450/udp 39451/tcp 39452/udp" "$BOX/out"
check "mentions LAN-scoped script" grep -qF "LAN-scoped firewall script" "$BOX/out"
check_not "no global --add-port" grep -qF -- "--add-port=" "$BOX/out"

scenario "UFW user.rules allows valid ACCEPT rules (single, multiport, range)"
new_box ufw_rules_ok
mkdir -p "$ROOT/etc/ufw"
echo "ENABLED=yes" >"$ROOT/etc/ufw/ufw.conf"
cat >"$ROOT/etc/ufw/user.rules" <<'EOF'
*filter
:ufw-user-input - [0:0]
### tuple ### allow udp 39450,39452 0.0.0.0/0 any 192.168.1.0/24 in
-A ufw-user-input -p udp -m multiport --dports 39450,39452 -s 192.168.1.0/24 -j ACCEPT
-A ufw-user-input -p tcp --dport 39451 -s 192.168.1.0/24 -j ACCEPT
EOF
run_doctor
check "reports OK for valid ufw user.rules" grep -qF "[ OK ] ufw is enabled and allows the three ports" "$BOX/out"

scenario "UFW user.rules rejects DROP/REJECT/RETURN/comment/substring/negation"
new_box ufw_rules_traps
mkdir -p "$ROOT/etc/ufw"
echo "ENABLED=yes" >"$ROOT/etc/ufw/ufw.conf"
cat >"$ROOT/etc/ufw/user.rules" <<'EOF'
# -A ufw-user-input -p udp --dport 39450 -j ACCEPT
-A ufw-user-input -p udp --dport 39450 -j DROP
-A ufw-user-input -p tcp --dport 39451 -j REJECT --reject-with tcp-reset
-A ufw-user-input -p udp --dport 39452 -j RETURN
-A ufw-user-input -p udp --dport 394501 -j ACCEPT
-A ufw-user-input -p tcp --dport 39450 -j ACCEPT
-A ufw-user-output -p udp --dport 39452 -j ACCEPT
-A ufw-user-input -p udp -m comment --comment "-p udp --dport 39450 -j ACCEPT" --dport 80 -j ACCEPT
-A ufw-user-input ! -p udp --dport 39452 -j ACCEPT
-A ufw-user-input -p udp ! --dport 39452 -j ACCEPT
EOF
EXTRA=(FAKE_IP_ROUTE4="$ROUTE4")
run_doctor
check "warns all three ports missing" grep -qF "[WARN] ufw is enabled and does not allow: 39450/udp 39451/tcp 39452/udp" "$BOX/out"
check "recommends LAN-scoped ufw rule" grep -qF "sudo ufw allow from 192.168.1.0/24 to any port 39450 proto udp" "$BOX/out"

scenario "UFW status fallback: ALLOW/ALLOW IN vs DENY/REJECT/OUT/v6/substring"
new_box ufw_status_ok
mkdir -p "$ROOT/etc/ufw"
echo "ENABLED=yes" >"$ROOT/etc/ufw/ufw.conf"
EXTRA=(
    FAKE_UFW_STATUS="Status: active

To                         Action      From
--                         ------      ----
39450/udp                  ALLOW       192.168.1.0/24
39451/tcp                  ALLOW IN    192.168.1.0/24
39452/udp                  ALLOW       192.168.1.0/24"
)
run_doctor
check "reports OK for ufw status ALLOW/ALLOW IN" grep -qF "[ OK ] ufw is enabled and allows the three ports" "$BOX/out"

new_box ufw_status_bad
mkdir -p "$ROOT/etc/ufw"
echo "ENABLED=yes" >"$ROOT/etc/ufw/ufw.conf"
EXTRA=(
    FAKE_UFW_STATUS="Status: active

To                         Action      From
--                         ------      ----
39450/udp                  DENY        Anywhere
39451/tcp                  REJECT      Anywhere
39452/udp                  ALLOW OUT   Anywhere
139450/udp                 ALLOW       Anywhere
39450/udp (v6)             ALLOW       Anywhere (v6)
39451/udp                  ALLOW       Anywhere"
)
run_doctor
check "warns all three ports missing from ufw status" grep -qF "[WARN] ufw is enabled and does not allow: 39450/udp 39451/tcp 39452/udp" "$BOX/out"

echo
echo "$PASSED checks passed, $FAILED failed"
[ "$FAILED" -eq 0 ]
